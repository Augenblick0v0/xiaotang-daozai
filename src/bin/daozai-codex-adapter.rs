#[cfg(windows)]
fn main() {
    match adapter::run() {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("岛仔 Codex 启动适配器仅支持 Windows");
    std::process::exit(1);
}

#[cfg(windows)]
mod adapter {
    use std::{
        env,
        ffi::OsString,
        fs::{self, File},
        io::{self, BufRead, Read, Write},
        net::{Ipv4Addr, SocketAddr, TcpStream},
        path::PathBuf,
        process::Command,
        sync::mpsc::{self, TryRecvError},
        time::Duration,
    };
    use tungstenite::{
        client::{client_with_config, IntoClientRequest},
        http::{header::AUTHORIZATION, HeaderValue, StatusCode},
        Error, Message, WebSocket,
    };
    use url::Url;

    const URL_VAR: &str = "DAOZAI_CODEX_APP_SERVER_URL";
    const TOKEN_FILE_VAR: &str = "DAOZAI_CODEX_APP_SERVER_TOKEN_FILE";
    const REAL_CLI_VAR: &str = "DAOZAI_CODEX_REAL_CLI";
    const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
    const POLL_INTERVAL: Duration = Duration::from_millis(35);
    const MAX_LINE_BYTES: usize = 64 << 20;
    const MAX_TOKEN_BYTES: u64 = 4096;
    const SERVER_VALUE_OPTIONS: &[&str] = &[
        "-c",
        "--config",
        "--enable",
        "--disable",
        "--mcp-launch-cwd",
        "--plugin-mcp-launch-cwd",
        "--startup-client-info",
    ];

    pub(super) fn run() -> Result<i32, &'static str> {
        let args: Vec<_> = env::args_os().skip(1).collect();
        if uses_shared_server(&args) {
            connect_and_forward()?;
            Ok(0)
        } else {
            delegate(&args)
        }
    }

    fn uses_shared_server(args: &[OsString]) -> bool {
        let mut args = args.iter();
        loop {
            match args.next().and_then(|arg| arg.to_str()) {
                Some("app-server") => break,
                Some("-c" | "--config" | "--enable" | "--disable") => {
                    args.next();
                }
                Some(arg)
                    if option_value(arg, &["--config", "--enable", "--disable"]).is_some() => {}
                _ => return false,
            }
        }
        while let Some(value) = args.next() {
            let Some(arg) = value.to_str() else {
                return false;
            };
            match arg {
                "--stdio" | "--analytics-default-enabled" | "--strict-config" => {}
                "--listen" => {
                    if !args.next().is_some_and(|value| value == "stdio://") {
                        return false;
                    }
                }
                "--listen=stdio://" => {}
                arg if SERVER_VALUE_OPTIONS.contains(&arg) => {
                    if args.next().is_none() {
                        return false;
                    }
                }
                arg if option_value(arg, SERVER_VALUE_OPTIONS).is_some() => {}
                _ => return false,
            }
        }
        true
    }

    fn option_value<'a>(arg: &'a str, names: &[&str]) -> Option<&'a str> {
        let (name, value) = arg.split_once('=')?;
        names.contains(&name).then_some(value)
    }

    fn delegate(args: &[OsString]) -> Result<i32, &'static str> {
        let cli = env::var_os(REAL_CLI_VAR)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute() && path.is_file())
            .ok_or("请在 DAOZAI_CODEX_REAL_CLI 中设置真实 Codex CLI 的绝对路径")?;
        let canonical = fs::canonicalize(&cli).map_err(|_| "无法定位真实 Codex CLI")?;
        let own = env::current_exe()
            .and_then(fs::canonicalize)
            .map_err(|_| "无法定位岛仔 Codex 启动适配器")?;
        if canonical == own {
            return Err("DAOZAI_CODEX_REAL_CLI 指向了岛仔启动适配器自身");
        }
        let status = Command::new(cli)
            .args(args)
            .env_remove(URL_VAR)
            .env_remove(TOKEN_FILE_VAR)
            .status()
            .map_err(|_| "无法启动真实 Codex CLI")?;
        Ok(status.code().unwrap_or(1))
    }

    fn endpoint_address(raw: &str) -> Result<(Url, SocketAddr), &'static str> {
        const ERROR: &str = "共享 Codex 地址须是 127.0.0.1 上的 ws:// 地址，路径为 / 或 /rpc";
        let endpoint = Url::parse(raw).map_err(|_| ERROR)?;
        if endpoint.scheme() != "ws"
            || endpoint.host_str() != Some("127.0.0.1")
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
            || !matches!(endpoint.path(), "/" | "/rpc")
        {
            return Err(ERROR);
        }
        let port = endpoint
            .port_or_known_default()
            .filter(|port| *port != 0)
            .ok_or(ERROR)?;
        Ok((endpoint, SocketAddr::from((Ipv4Addr::LOCALHOST, port))))
    }

    fn authorization() -> Result<HeaderValue, &'static str> {
        let path = env::var_os(TOKEN_FILE_VAR)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute() && path.is_file())
            .ok_or("请设置共享 Codex 本机令牌文件")?;
        let mut token = String::new();
        File::open(path)
            .and_then(|file| file.take(MAX_TOKEN_BYTES + 1).read_to_string(&mut token))
            .map_err(|_| "无法读取共享 Codex 本机令牌")?;
        let trimmed = token.trim();
        if token.len() as u64 > MAX_TOKEN_BYTES
            || trimmed.is_empty()
            || !trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._~+/=".contains(&b))
        {
            return Err("共享 Codex 本机令牌格式无效");
        }
        let mut value = HeaderValue::from_str(&format!("Bearer {trimmed}"))
            .map_err(|_| "共享 Codex 本机令牌格式无效")?;
        value.set_sensitive(true);
        Ok(value)
    }

    fn connect_and_forward() -> Result<(), &'static str> {
        let (endpoint, address) =
            endpoint_address(&env::var(URL_VAR).map_err(|_| "请设置共享 Codex 本机地址")?)?;
        let mut request = endpoint
            .as_str()
            .into_client_request()
            .map_err(|_| "共享 Codex 地址无效")?;
        request
            .headers_mut()
            .insert(AUTHORIZATION, authorization()?);
        let tcp = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)
            .map_err(|_| "无法连接共享 Codex 服务")?;
        tcp.set_read_timeout(Some(CONNECT_TIMEOUT))
            .map_err(|_| "无法设置共享 Codex 连接超时")?;
        tcp.set_write_timeout(Some(CONNECT_TIMEOUT))
            .map_err(|_| "无法设置共享 Codex 连接超时")?;
        let (mut socket, _) = client_with_config(request, tcp, None).map_err(|error| {
            use tungstenite::handshake::HandshakeError;
            if matches!(error, HandshakeError::Failure(Error::Http(ref response))
                       if matches!(response.status(), StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN))
            {
                "共享 Codex 服务未接受本机令牌"
            } else {
                "共享 Codex 服务握手失败"
            }
        })?;
        socket
            .get_mut()
            .set_read_timeout(Some(POLL_INTERVAL))
            .map_err(|_| "无法设置共享 Codex 读取超时")?;
        forward(&mut socket)
    }

    fn read_line(reader: &mut impl BufRead, line: &mut String) -> io::Result<usize> {
        line.clear();
        let length = reader.take((MAX_LINE_BYTES + 1) as u64).read_line(line)?;
        if length > MAX_LINE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Codex 请求行过长",
            ));
        }
        if line.ends_with('\n') {
            line.pop();
            if line.ends_with('\r') {
                line.pop();
            }
        }
        Ok(length)
    }

    fn forward(socket: &mut WebSocket<TcpStream>) -> Result<(), &'static str> {
        let (sender, input) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("codex-desktop-stdin".into())
            .spawn(move || {
                let mut reader = io::stdin().lock();
                let mut line = String::new();
                loop {
                    let message = match read_line(&mut reader, &mut line) {
                        Ok(0) => Ok(None),
                        Ok(_) if line.is_empty() => continue,
                        Ok(_) => Ok(Some(std::mem::take(&mut line))),
                        Err(_) => Err("无法读取 Codex 桌面消息"),
                    };
                    let finished = !matches!(message, Ok(Some(_)));
                    if sender.send(message).is_err() || finished {
                        break;
                    }
                }
            })
            .map_err(|_| "无法启动 Codex 桌面消息转发")?;
        let mut output = io::stdout().lock();
        loop {
            match input.try_recv() {
                Ok(Ok(Some(line))) => socket
                    .send(Message::Text(line.into()))
                    .map_err(|_| "无法发送 Codex 桌面消息")?,
                Ok(Err(error)) => return Err(error),
                Ok(Ok(None)) | Err(TryRecvError::Disconnected) => {
                    let _ = socket.close(None);
                    return Ok(());
                }
                Err(TryRecvError::Empty) => {}
            }
            match socket.read() {
                Ok(Message::Text(text)) => {
                    if text.contains(['\r', '\n']) {
                        return Err("共享 Codex 服务返回了多行消息");
                    }
                    writeln!(output, "{text}")
                        .and_then(|_| output.flush())
                        .map_err(|_| "无法向 Codex 桌面发送消息")?;
                }
                Ok(Message::Ping(_)) => socket.flush().map_err(|_| "无法维持共享 Codex 连接")?,
                Ok(Message::Pong(_)) => {}
                Ok(Message::Close(_)) => {
                    let _ = socket.flush();
                    return Ok(());
                }
                Ok(_) => return Err("共享 Codex 服务返回了不支持的消息类型"),
                Err(Error::Io(error))
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) => {}
                Err(Error::ConnectionClosed | Error::AlreadyClosed) => return Ok(()),
                Err(_) => return Err("共享 Codex 连接已中断"),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn args(values: &[&str]) -> Vec<OsString> {
            values.iter().map(OsString::from).collect()
        }

        #[test]
        fn desktop_start_is_forwarded_but_cli_commands_are_delegated() {
            assert!(uses_shared_server(&args(&[
                "-c",
                "features.code_mode_host=true",
                "app-server",
                "--analytics-default-enabled",
                "--mcp-launch-cwd",
                r"D:\桌面测试",
                "--plugin-mcp-launch-cwd",
                r"D:\其他目录",
                "--config=analytics.enabled=false",
                "--listen",
                "stdio://",
            ])));
            assert!(uses_shared_server(&args(&["app-server"])));
            for command in [
                &["app-server", "--print-startup-config"][..],
                &["app-server", "--help"],
                &["app-server", "--listen", "unix://"],
                &["app-server", "daemon", "version"],
                &["app-server", "generate-json-schema", "--out", "schema"],
                &["--version"],
                &["exec", "app-server"],
            ] {
                assert!(!uses_shared_server(&args(command)));
            }
        }

        #[test]
        fn endpoint_requires_literal_local_websocket_without_url_credentials() {
            for raw in ["ws://127.0.0.1:3456", "ws://127.0.0.1:3456/rpc"] {
                let (url, address) = endpoint_address(raw).unwrap();
                assert!(address.ip().is_loopback());
                assert!(url.path().starts_with('/'));
            }
            for raw in [
                "ws://localhost:3456",
                "wss://127.0.0.1:3456",
                "ws://127.0.0.2:3456",
                "ws://192.168.1.7:3456",
                "ws://user:pass@127.0.0.1:3456",
                "ws://127.0.0.1:3456/?token=example",
                "ws://127.0.0.1:3456/admin",
                "ws://[::1]:3456",
                "ws://127.0.0.1:0",
            ] {
                assert!(endpoint_address(raw).is_err());
            }
        }

        #[test]
        fn stdio_keeps_json_without_platform_line_terminators() {
            let mut input = io::Cursor::new(b"{\x22id\x22:1}\r\n{\x22id\x22:2}\n{\x22id\x22:3}");
            let mut line = String::new();
            for id in 1..=3 {
                assert!(read_line(&mut input, &mut line).unwrap() > 0);
                assert_eq!(line, format!("{{\x22id\x22:{id}}}"));
            }
            assert_eq!(read_line(&mut input, &mut line).unwrap(), 0);
        }
    }
}
