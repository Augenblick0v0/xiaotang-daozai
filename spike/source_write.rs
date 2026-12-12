//! 对已授权回环数据源的用户点击提供有限的 POST 代理。
use super::source_read::{check_cancelled, loopback_url, read_text};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, VecDeque},
    io,
    sync::{atomic::AtomicBool, Mutex, OnceLock},
    time::{Duration, Instant},
};

pub(super) const SECRET_SLOT: &str = "loopback-action";
const REQUEST_BYTES: usize = 8 * 1024;
const RESPONSE_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WriteSource {
    pub key: String,
    pub path: String,
}

pub(super) fn valid_sources(sources: &[WriteSource]) -> bool {
    let valid_piece = |piece: &str| !piece.is_empty() && piece.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    (1..=4).contains(&sources.len()) && sources.iter().enumerate().all(|(i, source)| {
        source.key.len() <= 40 && valid_piece(&source.key)
            && sources[..i].iter().all(|prior| prior.key != source.key)
            && source.path.len() <= 128
            && source.path.strip_prefix('/').is_some_and(|path| path.split('/').all(valid_piece))
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WriteRequest { pub key: String, pub method: String, pub body: Value }

impl WriteRequest {
    pub(super) fn valid(&self, sources: &[WriteSource]) -> bool {
        self.method == "POST" && valid_body(&self.body)
            && sources.iter().any(|source| source.key == self.key)
    }
}

pub(super) fn valid_body(body: &Value) -> bool {
    body.is_object() && body.to_string().len() <= REQUEST_BYTES
}

pub(super) fn valid_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 256
        && token.bytes().all(|b| b.is_ascii_alphanumeric() || b"._~+/-=".contains(&b))
}

pub(super) fn rate_limit(plugin: &str, now: Instant) -> io::Result<()> {
    static WRITES: OnceLock<Mutex<BTreeMap<String, VecDeque<Instant>>>> = OnceLock::new();
    let mut all = WRITES.get_or_init(Default::default).lock().map_err(|_| io::Error::other("本机动作限流状态不可用"))?;
    all.retain(|_, times| {
        while times.front().is_some_and(|old| now.duration_since(*old) >= Duration::from_secs(60)) { times.pop_front(); }
        !times.is_empty()
    });
    let times = all.entry(plugin.to_owned()).or_default();
    if times.len() >= 10 {
        return Err(io::Error::other("本机动作提交过快"));
    }
    times.push_back(now);
    Ok(())
}

pub(super) fn execute(
    plugin: &str, base: &str, sources: &[WriteSource], token: Option<&str>,
    request: &WriteRequest, cancelled: &AtomicBool,
) -> io::Result<Value> {
    let invalid = || io::Error::other("本机动作目标或请求无效");
    check_cancelled(cancelled)?;
    if !valid_sources(sources) || !request.valid(sources) || token.is_some_and(|token| !valid_token(token)) {
        return Err(invalid());
    }
    let source = sources.iter().find(|source| source.key == request.key).ok_or_else(invalid)?;
    let (mut url, addresses) = loopback_url(base).ok_or_else(invalid)?;
    url.set_path(&source.path);
    url.set_query(None);
    let agent = ureq::AgentBuilder::new().try_proxy_from_env(false).redirects(0)
        .resolver(move |_: &str| Ok(addresses.clone())).build();
    let mut post = agent.post(url.as_str()).timeout(Duration::from_secs(3))
        .set("Accept", "application/json").set("Content-Type", "application/json")
        .set("Accept-Encoding", "identity");
    let authorization = token.map(|value| format!("Bearer {value}"));
    if let Some(value) = &authorization { post = post.set_sensitive("Authorization", value); }
    rate_limit(plugin, Instant::now())?;
    check_cancelled(cancelled)?;
    let response = match post.send_string(&request.body.to_string()) {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(_) => return Err(io::Error::other("本机动作未收到回执，请查看状态后重试")),
    };
    let status = response.status();
    if (300..400).contains(&status) {
        return Err(io::Error::other("本机动作不允许重定向"));
    }
    let text = read_text(response.into_reader(), cancelled, RESPONSE_BYTES)?;
    if token.is_some_and(|token| super::source_https::contains_secret(&text, token)) {
        return Err(io::Error::other("本机动作回执包含配对凭据"));
    }
    let body: Value = serde_json::from_str(&text).map_err(|_| io::Error::other("本机动作回执不是有效 JSON"))?;
    Ok(json!({"status":status, "body":body}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::{BufRead, BufReader, Read, Write}, net::TcpListener};

    #[test]
    fn sends_one_json_post_to_the_granted_loopback_origin() {
        assert_eq!(write_with_response("test.loopback", r#"{"ok":true}"#).unwrap(), json!({"status":202,"body":{"ok":true}}));
    }

    #[test]
    fn keeps_reflected_pairing_tokens_out_of_action_results() {
        let error = write_with_response("test.private-loopback", r#"{"echo":"example\u002dsecret"}"#).unwrap_err();
        assert_eq!(error.to_string(), "本机动作回执包含配对凭据");
    }

    fn write_with_response(plugin: &str, text: &'static str) -> io::Result<Value> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/snapshot", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            assert_eq!(line.trim_end(), "POST /v1/actions HTTP/1.1");
            let mut bytes = 0;
            let mut authorized = false;
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" { break; }
                let (name, value) = line.trim_end().split_once(':').unwrap();
                if name.eq_ignore_ascii_case("content-length") { bytes = value.trim().parse().unwrap(); }
                if name.eq_ignore_ascii_case("authorization") { authorized = value.trim() == "Bearer example-secret"; }
            }
            let mut body = vec![0; bytes];
            reader.read_exact(&mut body).unwrap();
            assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({"enabled":true}));
            assert!(authorized);
            write!(stream, "HTTP/1.1 202 Accepted\r\nContent-Length: {}\r\n\r\n{text}", text.len()).unwrap();
        });
        let request = WriteRequest { key: "action".into(), method: "POST".into(), body: json!({"enabled":true}) };
        let sources = [WriteSource { key: "action".into(), path: "/v1/actions".into() }];
        let result = execute(plugin, &address, &sources, Some("example-secret"), &request, &AtomicBool::new(false));
        server.join().unwrap();
        result
    }

    #[test]
    fn rejects_paths_that_can_escape_the_authorized_origin_or_scope() {
        for path in ["https://example.com", "//example.com", "/a/../admin", "/a%2fb", "/a?token=1"] {
            assert!(!valid_sources(&[WriteSource { key: "test".into(), path: path.into() }]));
        }
        assert!(valid_sources(&[WriteSource { key: "test".into(), path: "/v1/actions".into() }]));
    }
}
