//! 允许插件在用户主动聚焦岛仔后，通过数字键切换已启用的页面。
use super::{EventName, LocalPlugins};
use eframe::egui::{Event, Key, Modifiers};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub(super) fn valid_keys(keys: &[String]) -> bool {
    !keys.is_empty() && keys.len() <= 10 && keys.iter().enumerate().all(|(i, key)| {
        matches!(key.as_bytes(), [b'0'..=b'9']) && !keys[..i].contains(key)
    })
}

pub(super) fn builtin_page(name: &str) -> Option<usize> {
    crate::app::PAGE_SHORTCUT_KEYS.iter().position(|key| *key == name)
}

pub(super) fn valid_page(name: &str) -> bool {
    builtin_page(name).is_some() || name.strip_prefix("plugin:").is_some_and(super::valid_id)
}

pub(crate) fn digit(event: &Event) -> Option<&'static str> {
    let Event::Key { key, pressed: true, repeat: false, modifiers: Modifiers::NONE, .. } = event else {
        return None;
    };
    Some(match key {
        Key::Num0 => "0", Key::Num1 => "1", Key::Num2 => "2", Key::Num3 => "3", Key::Num4 => "4",
        Key::Num5 => "5", Key::Num6 => "6", Key::Num7 => "7", Key::Num8 => "8", Key::Num9 => "9",
        _ => return None,
    })
}

pub(crate) struct Session {
    pub(crate) plugin: String,
    started: Instant,
    focused: bool,
    waiting: Option<(String, Instant)>,
}

impl Session {
    pub(crate) fn new(plugin: String) -> Self {
        Self { plugin, started: Instant::now(), focused: false, waiting: None }
    }

    pub(crate) fn valid(&mut self, focused: bool) -> bool {
        self.focused |= focused;
        focused || !self.focused && self.started.elapsed() < Duration::from_millis(350)
    }

    pub(crate) fn send(&mut self, host: &mut LocalPlugins, key: &str, pages: Vec<serde_json::Value>) {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        let token = SERIAL.fetch_add(1, Ordering::Relaxed).to_string();
        if host.queue_keyboard_key(&self.plugin, key, &token, pages) {
            self.waiting = Some((token, Instant::now()));
        }
    }

    pub(crate) fn accept(&mut self, token: &str) -> bool {
        if self.waiting.as_ref().is_some_and(|(expected, requested)| {
            expected == token && requested.elapsed() < Duration::from_secs(3)
        }) {
            self.waiting = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn pending(&self) -> bool {
        !self.focused || self.waiting.as_ref().is_some_and(|(_, sent)| sent.elapsed() < Duration::from_secs(3))
    }
}

impl LocalPlugins {
    pub(crate) fn keyboard_keys(&self, id: &str) -> Option<&[String]> {
        let record = self.records.get(id)?;
        if !record.enabled || !record.owner_on(false, false, false) {
            return None;
        }
        record.package.as_ref()?.manifest.keyboard_keys.as_deref()
    }

    fn queue_keyboard_key(&mut self, id: &str, key: &str, token: &str, pages: Vec<serde_json::Value>) -> bool {
        if !self.keyboard_keys(id).is_some_and(|keys| keys.iter().any(|allowed| allowed == key)) {
            return false;
        }
        self.queue_host_event(id, EventName::KeyboardKey, serde_json::json!({
            "id": token, "at": chrono::Utc::now().timestamp(), "key": key, "pages": pages,
        }))
    }

    pub(crate) fn take_keyboard_jump(&mut self) -> Option<(String, String)> {
        self.keyboard_jump.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_accepts_plain_digits_and_distinguishes_plugin_ids_from_builtin_pages() {
        assert!(valid_keys(&["1".into(), "4".into()]));
        for invalid in [vec![], vec!["10".into()], vec!["A".into()], vec!["1".into(), "1".into()]] {
            assert!(!valid_keys(&invalid));
        }
        assert_eq!(builtin_page("calendar"), Some(crate::app::CALENDAR_PAGE));
        assert!(valid_page("plugin:test.other-plugin"));
        assert!(!valid_page("test.other-plugin"));
        assert!(!valid_page("plugin:../../hidden"));
        let key = |modifiers, repeat| Event::Key {key:Key::Num1, physical_key:None, pressed:true, repeat, modifiers};
        assert_eq!(digit(&key(Modifiers::NONE, false)), Some("1"));
        assert_eq!(digit(&key(Modifiers::CTRL, false)), None);
        assert_eq!(digit(&key(Modifiers::NONE, true)), None);
    }
}
