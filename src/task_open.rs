//! Route by the emitting host. Only a local desktop thread UUID can form a URI.
use crate::{task_meta::TaskTarget, task_scan::Source};

#[derive(Debug, PartialEq, Eq)]
enum Route {
    Desktop(String),
    Window(&'static str),
    Unknown,
}

fn route(target: &TaskTarget) -> Route {
    let host = target.originator.to_ascii_lowercase();
    if host.starts_with("orca_") || host == "orca" {
        return Route::Window("Orca.exe");
    }
    match target.source {
        Source::Dsh => Route::Window("DeepSeek Harness.exe"),
        Source::Codex
            if matches!(
                host.as_str(),
                "codex_desktop" | "codex desktop" | "codex_app"
            ) =>
        {
            let id = target.id.strip_prefix("codex:").unwrap_or("");
            if id.len() == 36
                && id.bytes().enumerate().all(|(i, b)| {
                    if matches!(i, 8 | 13 | 18 | 23) {
                        b == b'-'
                    } else {
                        b.is_ascii_hexdigit()
                    }
                })
            {
                Route::Desktop(format!("codex://threads/{id}"))
            } else {
                Route::Window("Codex.exe")
            }
        }
        Source::Codex if host.is_empty() => Route::Window("Codex.exe"),
        Source::Codex if host == "codex_vscode" => Route::Window("Code.exe"),
        _ => Route::Unknown,
    }
}

#[cfg(windows)]
pub fn open(target: &TaskTarget) -> &'static str {
    let exe = match route(target) {
        Route::Desktop(uri) => {
            if crate::native::open_uri(&uri) {
                return "已请求 Codex 打开对应会话";
            }
            "Codex.exe"
        }
        Route::Window(exe) => exe,
        Route::Unknown => return "无法确定对应的终端或窗口，请在原客户端查看",
    };
    if crate::native::focus_process_window(exe) {
        if exe == "Orca.exe" {
            "已唤起 Orca，请在窗口中选择会话"
        } else {
            "已唤起客户端，请在窗口中选择会话"
        }
    } else {
        "未找到唯一可激活的客户端窗口"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ai_task_open_uses_host_and_never_a_path() {
        let mut t = TaskTarget {
            source: Source::Codex,
            id: "codex:12345678-0000-0000-0000-000000000001".into(),
            originator: "orca_desktop".into(),
            turn: "turn".into(),
        };
        assert_eq!(route(&t), Route::Window("Orca.exe"));
        t.originator = "codex_desktop".into();
        assert_eq!(
            route(&t),
            Route::Desktop("codex://threads/12345678-0000-0000-0000-000000000001".into())
        );
        t.id.push_str("?other");
        assert_eq!(route(&t), Route::Window("Codex.exe"));
        t.originator = "codex_cli_rs".into();
        assert_eq!(route(&t), Route::Unknown);
    }
}
