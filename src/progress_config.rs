//! 岛仔进度 MCP 的可逆客户端配置。
//!
//! 只处理 Codex 的 `<CODEX_HOME>/config.toml`，并且只维护岛仔自己写进去的那一段：
//! 段首段尾各有标记，段内内容与当前程序路径完全一致时才算「岛仔维护中」。
//! 用户改过、标记残缺或已有 Pacer 等服务时只解释原因，不做任何写入，
//! 仅提取服务名，不展示其他配置值。
//!
//! 写入走与设置文件相同的「同目录临时文件 + 原子替换」，并在写入前重读一次，
//! 确认配置没有被其他程序改过；真正要改文件时先把原内容备份成
//! `config.toml.daozai-progress.bak`（与配置同目录，属于用户私有目录）。

use std::{
    fs, io,
    path::{Path, PathBuf},
};

const BEGIN: &str = "# daozai-progress:begin";
const END: &str = "# daozai-progress:end";
const SERVER: &str = "daozai_progress";
const ARG: &str = "--progress-mcp";
const BACKUP: &str = "daozai-progress.bak";
/// 受控验证时才允许把调试构建注册成上报服务。
const DEBUG_PATH_OK: &str = "DAOZAI_PROGRESS_DEBUG_PATH_OK";

/// Codex 的配置根：优先 `CODEX_HOME`，其次用户目录下的 `.codex`。
pub fn codex_home() -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("CODEX_HOME") {
        if !value.is_empty() {
            return Some(PathBuf::from(value));
        }
    }
    for key in ["USERPROFILE", "HOME"] {
        if let Some(value) = std::env::var_os(key) {
            if !value.is_empty() {
                return Some(PathBuf::from(value).join(".codex"));
            }
        }
    }
    None
}

/// 将要读写的 Codex 配置文件；无法定位时为 `None`。
pub fn config_path() -> Option<PathBuf> {
    codex_home().map(|home| home.join("config.toml"))
}

/// 只读检测：返回一行行中文状态，供设置页显示。
///
/// 只记录段名与标记状态。
pub fn detect() -> String {
    let Some(path) = config_path() else {
        return "岛仔进度 MCP：未找到 CODEX_HOME 或用户目录，无法定位 Codex 配置。".to_owned();
    };
    let exe = std::env::current_exe().ok();
    detect_at(&path, exe.as_deref())
}

/// 写入岛仔进度上报段。返回中文结果，失败时说明为什么没有改动配置。
pub fn install() -> Result<String, String> {
    let path = config_path().ok_or_else(|| {
        "未找到 CODEX_HOME 或用户目录，无法定位 Codex 配置，岛仔未做任何修改。".to_owned()
    })?;
    let exe = std::env::current_exe()
        .map_err(|error| format!("无法确认岛仔自己的程序路径（{error}），未做任何修改。"))?;
    if looks_provisional(&exe) && std::env::var_os(DEBUG_PATH_OK).is_none() {
        return Err(format!(
            "{} 是调试构建里的临时程序，注册成正式上报服务后客户端下次启动会指向不存在的位置，岛仔没有写入配置。请改用安装后的 daozai.exe。",
            exe.display()
        ));
    }
    install_at(&path, &exe)
}

/// 撤销岛仔写入的段落；只删自己维护的那一段，其他内容一字不改。
pub fn uninstall() -> Result<String, String> {
    let path = config_path().ok_or_else(|| {
        "未找到 CODEX_HOME 或用户目录，无法定位 Codex 配置，岛仔未做任何修改。".to_owned()
    })?;
    let exe = std::env::current_exe()
        .map_err(|error| format!("无法确认岛仔自己的程序路径（{error}），未做任何修改。"))?;
    uninstall_at(&path, &exe)
}

/// 调试构建（`target/debug`）里的程序不算稳定的服务命令。
fn looks_provisional(exe: &Path) -> bool {
    let lowered = exe.to_string_lossy().to_lowercase();
    lowered.replace('\\', "/").contains("/debug/")
}

/// 岛仔期望写进配置的整段文本（含标记行与结尾换行）。
fn expected_block(exe: &Path) -> String {
    format!(
        "{BEGIN}\n# 岛仔维护的进度上报段，要撤销请在设置里卸载，不要手工删改本段。\n[mcp_servers.{SERVER}]\ncommand = {}\nargs = [\"{ARG}\"]\n{END}\n",
        toml_string(&exe.to_string_lossy())
    )
}

/// 把任意路径写成合法的 TOML 基本字符串。
fn toml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if (control as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04X}", control as u32))
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// 按行切分但保留原有换行符，便于逐字节还原。
struct Parsed<'a> {
    bom: bool,
    lines: Vec<&'a str>,
}

impl<'a> Parsed<'a> {
    fn new(text: &'a str) -> Self {
        let (bom, body) = match text.strip_prefix('\u{feff}') {
            Some(body) => (true, body),
            None => (false, text),
        };
        Self {
            bom,
            lines: body.split_inclusive('\n').collect(),
        }
    }

    fn render(&self, lines: &[&str]) -> String {
        let mut out = String::new();
        if self.bom {
            out.push('\u{feff}');
        }
        for line in lines {
            out.push_str(line);
        }
        out
    }
}

#[derive(Default)]
struct Scan {
    begin: Option<usize>,
    end: Option<usize>,
    /// 标记重复出现，或只有一半。
    broken: bool,
    /// 出现过的 `[mcp_servers.*]` 段名；只记名字。
    servers: Vec<String>,
}

impl Scan {
    fn has_server(&self, name: &str) -> bool {
        self.servers.iter().any(|server| server == name)
    }

    fn reporting_peer(&self) -> Option<&String> {
        self.servers
            .iter()
            .find(|server| server.to_lowercase().contains("pacer"))
    }

    fn others(&self) -> usize {
        self.servers
            .iter()
            .filter(|server| server.as_str() != SERVER && !server.to_lowercase().contains("pacer"))
            .count()
    }
}

fn scan(lines: &[&str]) -> Scan {
    let mut found = Scan::default();
    for (index, raw) in lines.iter().enumerate() {
        let line = raw.trim_end_matches(|c| c == '\n' || c == '\r');
        let trimmed = line.trim();
        if trimmed.starts_with(BEGIN) {
            if found.begin.replace(index).is_some() {
                found.broken = true;
            }
        }
        if trimmed.starts_with(END) {
            if found.end.replace(index).is_some() {
                found.broken = true;
            }
        }
    }
    match server_names(&lines.concat()) {
        Ok(names) => found.servers = names,
        Err(_) => found.broken = true,
    }
    found
}

// Parse structure only. Never serialize other parts of the user's TOML or echo parser errors.
fn server_names(text: &str) -> Result<Vec<String>, String> {
    let doc = toml_edit::Document::parse(text.trim_start_matches('\u{feff}'))
        .map_err(|_| "Codex 配置不是有效的 TOML，未写入。".to_string())?;
    let Some(servers) = doc.get("mcp_servers") else {
        return Ok(Vec::new());
    };
    let table = servers
        .as_table_like()
        .ok_or_else(|| "mcp_servers 格式不支持，未写入。".to_string())?;
    Ok(table.iter().map(|(name, _)| name.to_owned()).collect())
}

const JOINED: &str = "# daozai-progress:begin joined";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Block {
    Absent,
    Intact,
    Drifted,
    Broken,
}

fn block_state(parsed: &Parsed, found: &Scan, expected: &str) -> Block {
    if found.broken {
        return Block::Broken;
    }
    match (found.begin, found.end) {
        (None, None) => Block::Absent,
        (Some(begin), Some(end)) if end >= begin => {
            let block = parsed.lines[begin..=end].concat().replace("\r\n", "\n");
            if found.has_server(SERVER)
                && (block == expected || block == expected.replacen(BEGIN, JOINED, 1))
            {
                Block::Intact
            } else {
                Block::Drifted
            }
        }
        _ => Block::Broken,
    }
}

fn read_config(path: &Path) -> Result<Option<String>, String> {
    match fs::read(path) {
        Ok(bytes) => String::from_utf8(bytes).map(Some).map_err(|_| {
            format!(
                "{} 不是 UTF-8 文本，岛仔无法安全改写，未做任何修改。",
                path.display()
            )
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!(
            "无法读取 {}（{error}），岛仔未做任何修改。",
            path.display()
        )),
    }
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(format!(".{BACKUP}"));
    path.with_file_name(name)
}

/// 备份原内容后同目录原子替换；写入前重读一次，确认没被其他程序改过。
fn write_config(
    path: &Path,
    previous: Option<&str>,
    body: &str,
) -> Result<Option<PathBuf>, String> {
    if read_config(path)?.as_deref() != previous {
        return Err(format!(
            "{} 在写入前被其他程序修改，岛仔没有写入，请重试。",
            path.display()
        ));
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|error| {
                format!(
                    "无法创建 {}（{error}），岛仔未做任何修改。",
                    parent.display()
                )
            })?;
        }
    }
    let backup = match previous {
        Some(text) => {
            let mut target = backup_path(path);
            if target.exists() {
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos();
                target.set_extension(format!("{stamp}.bak"));
            }
            fs::write(&target, text).map_err(|error| {
                format!(
                    "无法备份 {}（{error}），岛仔未做任何修改。",
                    target.display()
                )
            })?;
            Some(target)
        }
        None => None,
    };
    crate::model::atomic_write(path, body.as_bytes())
        .map_err(|error| format!("写入 {} 失败（{error}），原配置未被改动。", path.display()))?;
    Ok(backup)
}

fn drift_message(path: &Path, found: &Scan, expected: &str) -> String {
    match (found.begin, found.end) {
        (Some(begin), Some(end)) if end >= begin => format!(
            "{} 第 {}–{} 行是岛仔进度段，但内容和岛仔维护的不一致，岛仔没有改动配置。要保留你的写法就不要再安装；要换回岛仔的写法，请先删除这几行再重试。岛仔期望的内容是：\n{expected}",
            path.display(),
            begin + 1,
            end + 1
        ),
        _ => format!("{} 里的岛仔进度标记不完整，岛仔没有改动配置。", path.display()),
    }
}

fn detect_at(path: &Path, exe: Option<&Path>) -> String {
    let text = match read_config(path) {
        Ok(Some(text)) => text,
        Ok(None) => {
            return format!(
                "岛仔进度 MCP：未安装（{} 还不存在）。\n其他上报服务：未检测到 Pacer",
                path.display()
            )
        }
        Err(message) => return format!("岛仔进度 MCP：无法检测，{message}"),
    };
    let parsed = Parsed::new(&text);
    let found = scan(&parsed.lines);
    let manual = found.has_server(SERVER);
    let state = match exe {
        Some(exe) => match block_state(&parsed, &found, &expected_block(exe)) {
            Block::Intact => "已安装，段内容与当前程序一致",
            Block::Drifted => "已存在岛仔进度段，但内容被修改过（不会自动覆盖，也不会自动删除）",
            Block::Broken => "岛仔进度标记残缺或重复（不会自动覆盖，也不会自动删除）",
            Block::Absent if manual => "检测到同名服务段，但没有岛仔标记（不会自动改动）",
            Block::Absent => "未安装",
        },
        None => {
            if found.begin.is_some() || manual {
                "已存在岛仔进度段（无法确认当前程序路径，未比对内容）"
            } else {
                "未安装"
            }
        }
    };
    let mut summary = format!(
        "岛仔进度 MCP：{state}\n配置文件：{}\n服务名：mcp_servers.{SERVER}",
        path.display()
    );
    match found.reporting_peer() {
        Some(name) => summary.push_str(&format!(
            "\n其他上报服务：检测到 Pacer（mcp_servers.{name}），同一个客户端只保留一个上报服务"
        )),
        None => summary.push_str("\n其他上报服务：未检测到 Pacer"),
    }
    let others = found.others();
    if others > 0 {
        summary.push_str(&format!("\n其他 MCP 服务：{others} 个（只显示数量）"));
    }
    summary
}

fn install_at(path: &Path, exe: &Path) -> Result<String, String> {
    let current = read_config(path)?;
    let text = current.clone().unwrap_or_default();
    let parsed = Parsed::new(&text);
    let found = scan(&parsed.lines);
    let expected = expected_block(exe);
    match block_state(&parsed, &found, &expected) {
        Block::Intact => {
            return Ok(format!(
                "岛仔进度 MCP 已经装好，{} 无需改动。",
                path.display()
            ))
        }
        Block::Drifted => return Err(drift_message(path, &found, &expected)),
        Block::Broken => {
            return Err(format!(
                "{} 里的岛仔进度标记残缺或重复，岛仔没有改动配置。请先手工删除这些标记行后重试。",
                path.display()
            ))
        }
        Block::Absent => {}
    }
    if found.has_server(SERVER) {
        return Err(format!(
            "{} 里已经有手写的 [mcp_servers.{SERVER}] 段，岛仔没有改动配置。请先删除该段，或保留你自己的写法。",
            path.display()
        ));
    }
    if let Some(peer) = found.reporting_peer() {
        return Err(format!(
            "检测到已经安装的 Pacer 上报服务（mcp_servers.{peer}），同一个客户端只保留一个进度上报服务，岛仔没有改动配置。要换成岛仔，请先卸载 Pacer，或继续使用现有上报服务。"
        ));
    }
    let mut body = text;
    if !body.is_empty() && !body.ends_with('\n') {
        body.push('\n');
        body.push_str(&expected.replacen(BEGIN, JOINED, 1));
    } else {
        body.push_str(&expected);
    }
    if !server_names(&body)?.iter().any(|name| name == SERVER) {
        return Err("无法安全追加进度段。".into());
    }
    let lines = expected.lines().count();
    match write_config(path, current.as_deref(), &body)? {
        Some(backup) => Ok(format!(
            "已写入岛仔进度上报服务（{lines} 行，mcp_servers.{SERVER}），原配置已备份到 {}。重启客户端后生效。",
            backup.display()
        )),
        None => Ok(format!(
            "已新建 {} 并写入岛仔进度上报服务（{lines} 行，mcp_servers.{SERVER}）。重启客户端后生效。",
            path.display()
        )),
    }
}

fn uninstall_at(path: &Path, exe: &Path) -> Result<String, String> {
    let Some(current) = read_config(path)? else {
        return Ok(format!(
            "{} 不存在，没有需要撤销的岛仔进度段。",
            path.display()
        ));
    };
    let parsed = Parsed::new(&current);
    let found = scan(&parsed.lines);
    let expected = expected_block(exe);
    match block_state(&parsed, &found, &expected) {
        Block::Absent => return Ok(format!("{} 里没有岛仔进度段，配置未改动。", path.display())),
        Block::Drifted => return Err(drift_message(path, &found, &expected)),
        Block::Broken => {
            return Err(format!(
                "{} 里的岛仔进度标记残缺或重复，岛仔没有改动配置。请手工删除这些标记行。",
                path.display()
            ))
        }
        Block::Intact => {}
    }
    let (begin, end) = match (found.begin, found.end) {
        (Some(begin), Some(end)) if end >= begin => (begin, end),
        _ => {
            return Err(format!(
                "{} 里的岛仔进度标记不完整，岛仔没有改动配置。",
                path.display()
            ))
        }
    };
    let mut kept = parsed.lines.clone();
    kept.drain(begin..=end);
    let mut body = parsed.render(&kept);
    if parsed.lines[begin].trim() == JOINED
        && begin > 0
        && begin == kept.len()
        && body.ends_with('\n')
    {
        body.pop();
    }
    if server_names(&body)?.iter().any(|name| name == SERVER) {
        return Err("检测到额外的岛仔配置，未改动。".into());
    }
    write_config(path, Some(&current), &body)?;
    Ok(format!(
        "已从 {} 删除岛仔进度段（第 {}–{} 行），其他配置一字未改。",
        path.display(),
        begin + 1,
        end + 1
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Temp {
        root: PathBuf,
    }

    impl Temp {
        fn new(tag: &str) -> Self {
            static SEQUENCE: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "daozai-progress-{tag}-{}-{}",
                std::process::id(),
                SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn file(&self) -> PathBuf {
            self.root.join("config.toml")
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn exe() -> &'static Path {
        Path::new("C:\\Program Files\\Daozai\\daozai.exe")
    }

    const USER_CONFIG: &str = "# 用户自己的注释\r\nmodel = \"gpt-5\"\r\n\r\n[mcp_servers.other]\r\ncommand = \"other.exe\"\r\n";

    #[test]
    fn install_appends_only_its_own_block() {
        let temp = Temp::new("install");
        let path = temp.file();
        fs::write(&path, USER_CONFIG).unwrap();

        let message = install_at(&path, exe()).unwrap();
        assert!(message.contains("已写入岛仔进度上报服务"), "{message}");
        let body = fs::read_to_string(&path).unwrap();
        assert!(
            body.starts_with(USER_CONFIG),
            "其他内容必须保持原样：{body}"
        );
        assert!(body.contains("[mcp_servers.daozai_progress]"));
        assert!(body.contains("args = [\"--progress-mcp\"]"));
        assert!(body.contains("C:\\\\Program Files\\\\Daozai\\\\daozai.exe"));
        assert!(body.ends_with(&format!("{END}\n")));

        let backup = backup_path(&path);
        assert_eq!(fs::read_to_string(backup).unwrap(), USER_CONFIG);

        let detected = detect_at(&path, Some(exe()));
        assert!(
            detected.contains("已安装，段内容与当前程序一致"),
            "{detected}"
        );
        assert!(detected.contains("未检测到 Pacer"), "{detected}");
        assert!(detected.contains("其他 MCP 服务：1 个"), "{detected}");
    }

    #[test]
    fn install_is_idempotent_and_leaves_no_temp_files() {
        let temp = Temp::new("idempotent");
        let path = temp.file();
        fs::write(&path, USER_CONFIG).unwrap();
        install_at(&path, exe()).unwrap();
        let first = fs::read(&path).unwrap();

        let message = install_at(&path, exe()).unwrap();
        assert!(message.contains("无需改动"), "{message}");
        assert_eq!(fs::read(&path).unwrap(), first);

        let leftovers: Vec<_> = fs::read_dir(&temp.root)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn install_refuses_existing_pacer_and_keeps_config() {
        let temp = Temp::new("pacer");
        let path = temp.file();
        let config = "[mcp_servers.pacer]\ncommand = \"pacer.exe\"\n";
        fs::write(&path, config).unwrap();
        let error = install_at(&path, exe()).unwrap_err();
        assert!(error.contains("Pacer"), "{error}");
        assert_eq!(fs::read_to_string(&path).unwrap(), config);

        let detected = detect_at(&path, Some(exe()));
        assert!(detected.contains("未安装"), "{detected}");
        assert!(
            detected.contains("检测到 Pacer（mcp_servers.pacer）"),
            "{detected}"
        );
    }

    #[test]
    fn install_refuses_hand_written_section() {
        let temp = Temp::new("manual");
        let path = temp.file();
        let config = "[mcp_servers.daozai_progress]\ncommand = \"x.exe\"\n";
        fs::write(&path, config).unwrap();
        let error = install_at(&path, exe()).unwrap_err();
        assert!(error.contains("手写"), "{error}");
        assert_eq!(fs::read_to_string(&path).unwrap(), config);
    }

    #[test]
    fn user_edit_blocks_both_directions() {
        let temp = Temp::new("drift");
        let path = temp.file();
        fs::write(&path, USER_CONFIG).unwrap();
        install_at(&path, exe()).unwrap();
        let edited = fs::read_to_string(&path)
            .unwrap()
            .replace(END, "percent_default = 50\n# daozai-progress:end");
        fs::write(&path, &edited).unwrap();

        let install = install_at(&path, exe()).unwrap_err();
        assert!(install.contains("不一致"), "{install}");
        assert!(install.contains("岛仔期望的内容是"), "{install}");
        let uninstall = uninstall_at(&path, exe()).unwrap_err();
        assert!(uninstall.contains("不一致"), "{uninstall}");
        assert_eq!(fs::read_to_string(&path).unwrap(), edited);

        let detected = detect_at(&path, Some(exe()));
        assert!(detected.contains("内容被修改过"), "{detected}");
    }

    #[test]
    fn uninstall_restores_the_original_bytes() {
        let temp = Temp::new("uninstall");
        let path = temp.file();
        fs::write(&path, USER_CONFIG).unwrap();
        install_at(&path, exe()).unwrap();
        let message = uninstall_at(&path, exe()).unwrap();
        assert!(message.contains("其他配置一字未改"), "{message}");
        assert_eq!(fs::read_to_string(&path).unwrap(), USER_CONFIG);

        let again = uninstall_at(&path, exe()).unwrap();
        assert!(again.contains("没有岛仔进度段"), "{again}");
        assert_eq!(fs::read_to_string(&path).unwrap(), USER_CONFIG);
    }

    #[test]
    fn uninstall_without_file_is_a_no_op() {
        let temp = Temp::new("absent");
        let message = uninstall_at(&temp.file(), exe()).unwrap();
        assert!(message.contains("不存在"), "{message}");
        assert!(!temp.file().exists());
    }

    #[test]
    fn install_creates_missing_file_and_directory() {
        let temp = Temp::new("create");
        let path = temp.root.join("nested").join("config.toml");
        let message = install_at(&path, exe()).unwrap();
        assert!(message.contains("已新建"), "{message}");
        let body = fs::read_to_string(&path).unwrap();
        assert!(body.starts_with(BEGIN), "{body}");
        assert!(detect_at(&path, Some(exe())).contains("已安装"));
    }

    #[test]
    fn broken_marks_refuse_both_operations() {
        let temp = Temp::new("broken");
        let path = temp.file();
        let config = format!("{BEGIN}\n[mcp_servers.other]\n");
        fs::write(&path, &config).unwrap();
        assert!(install_at(&path, exe()).unwrap_err().contains("残缺"));
        assert!(uninstall_at(&path, exe()).unwrap_err().contains("残缺"));
        assert_eq!(fs::read_to_string(&path).unwrap(), config);

        let doubled = format!("{BEGIN}\n[mcp_servers.{SERVER}]\n{END}\n{END}\n");
        fs::write(&path, &doubled).unwrap();
        assert!(install_at(&path, exe()).unwrap_err().contains("残缺或重复"));
        assert_eq!(fs::read_to_string(&path).unwrap(), doubled);
    }

    #[test]
    fn non_utf8_config_is_left_alone() {
        let temp = Temp::new("bytes");
        let path = temp.file();
        fs::write(&path, [0xff, 0xfe, 0x00, 0x41]).unwrap();
        let error = install_at(&path, exe()).unwrap_err();
        assert!(error.contains("UTF-8"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), vec![0xff, 0xfe, 0x00, 0x41]);
        assert!(detect_at(&path, Some(exe())).contains("无法检测"));
    }

    #[test]
    fn byte_order_mark_and_missing_final_newline_survive_install() {
        let temp = Temp::new("bom");
        let path = temp.file();
        let config = "\u{feff}model = \"gpt-5\"";
        fs::write(&path, config).unwrap();
        install_at(&path, exe()).unwrap();
        let body = fs::read_to_string(&path).unwrap();
        assert!(body.starts_with('\u{feff}'), "{body}");
        assert!(body.starts_with("\u{feff}model = \"gpt-5\"\n"), "{body}");
        uninstall_at(&path, exe()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), config);
    }

    #[test]
    fn toml_string_escapes_windows_paths_and_quotes() {
        assert_eq!(toml_string("C:\\a\\b.exe"), r#""C:\\a\\b.exe""#);
        assert_eq!(toml_string("a\"b"), r#""a\"b""#);
        assert_eq!(toml_string("tab\there"), r#""tab\there""#);
    }

    #[test]
    fn provisional_debug_builds_are_not_registered() {
        assert!(looks_provisional(Path::new(
            "C:\\w\\target\\debug\\daozai.exe"
        )));
        assert!(looks_provisional(Path::new("/w/target/debug/daozai")));
        assert!(!looks_provisional(Path::new(
            "C:\\w\\target\\release\\daozai.exe"
        )));
        assert!(!looks_provisional(exe()));
    }

    #[test]
    fn editor_crlf_conversion_preserves_uninstall_and_original_backup() {
        let temp = Temp::new("crlf");
        let path = temp.file();
        let orig = "model = 'a'\n";
        fs::write(&path, orig).unwrap();
        install_at(&path, exe()).unwrap();
        fs::write(
            &path,
            fs::read_to_string(&path).unwrap().replace('\n', "\r\n"),
        )
        .unwrap();
        uninstall_at(&path, exe()).unwrap();
        assert_eq!(fs::read_to_string(backup_path(&path)).unwrap(), orig);
        assert_eq!(fs::read_to_string(path).unwrap(), "model = 'a'\r\n");
    }

    #[test]
    fn quoted_and_inline_pacer_are_detected() {
        for text in [
            "[ mcp_servers . 'pacer' ] # note",
            "mcp_servers = { pacer = {} }",
            "[mcp_servers.pacer.env]",
        ] {
            assert_eq!(server_names(text).unwrap(), ["pacer"]);
        }
        assert!(server_names("[broken").is_err());
    }
}
