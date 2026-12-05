//! 监听 Windows 为当前用户记录的摄像头和麦克风活动。

use crate::system::notification_wake::NotificationEvent;
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::{
    Foundation::{
        ERROR_CANCELLED, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS, ERROR_PATH_NOT_FOUND,
        ERROR_UNSUPPORTED_TYPE, WAIT_OBJECT_0, WIN32_ERROR,
    },
    System::{
        Registry::{
            RegCloseKey, RegEnumKeyExW, RegGetValueW, RegNotifyChangeKeyValue, RegOpenKeyExW, HKEY,
            HKEY_CURRENT_USER, KEY_READ, REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME,
            RRF_RT_REG_QWORD,
        },
        Threading::{WaitForMultipleObjects, WaitForSingleObject, INFINITE},
    },
};

const CONSENT_STORE: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore");
const RETRY_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, PartialEq, Eq, Serialize)]
struct Devices {
    camera: Vec<String>,
    microphone: Vec<String>,
}

struct Sample {
    devices: Option<Devices>,
    at: i64,
}

impl Sample {
    fn new(devices: Option<Devices>) -> Self {
        Self {
            devices,
            at: chrono::Utc::now().timestamp(),
        }
    }
}

#[derive(Default, PartialEq, Eq)]
enum Subscription {
    #[default]
    Pending,
    Ready,
    Unavailable,
}

#[derive(Default)]
pub(super) struct Monitor {
    watcher: Option<Watcher>,
    // 一个订阅先收到当前快照，再收到变化。关闭后要重新收当前快照。
    subscribers: BTreeMap<String, Subscription>,
    current: Option<Sample>,
    retry_at: Option<Instant>,
    sequence: u64,
}

impl Monitor {
    pub(super) fn forget(&mut self, id: &str) {
        self.subscribers.remove(id);
        if self.subscribers.is_empty() {
            self.reset();
        }
    }

    pub(super) fn retain(&mut self, keep: impl Fn(&str) -> bool) {
        self.subscribers.retain(|id, _| keep(id));
        if self.subscribers.is_empty() {
            self.reset();
        }
    }

    fn reset(&mut self) {
        self.watcher = None;
        self.current = None;
        self.retry_at = None;
    }

    pub(super) fn poll(&mut self, active: BTreeSet<String>) -> Vec<(String, Value)> {
        self.subscribers.retain(|id, _| active.contains(id));
        for id in active {
            self.subscribers.entry(id).or_default();
        }
        if self.subscribers.is_empty() {
            self.reset();
            return Vec::new();
        }

        let now = Instant::now();
        if self
            .watcher
            .as_ref()
            .is_some_and(|watch| watch.worker.is_finished())
        {
            self.watcher = None;
            self.retry_at = Some(now + RETRY_INTERVAL);
            return self.deliver(Some(Sample::new(None)));
        }
        if self.watcher.is_none() && self.retry_at.is_none_or(|at| now >= at) {
            self.watcher = Watcher::start().ok();
            if self.watcher.is_none() {
                self.retry_at = Some(now + RETRY_INTERVAL);
                return self.deliver(Some(Sample::new(None)));
            }
            self.retry_at = None;
        }
        let sample = self.watcher.as_ref().and_then(Watcher::take_sample);
        self.deliver(sample)
    }

    fn deliver(&mut self, incoming: Option<Sample>) -> Vec<(String, Value)> {
        let changed = incoming.is_some_and(|sample| {
            if self
                .current
                .as_ref()
                .is_some_and(|current| current.devices == sample.devices)
            {
                return false;
            }
            self.current = Some(sample);
            true
        });
        let Some(sample) = &self.current else {
            return Vec::new();
        };
        self.subscribers
            .iter_mut()
            .filter_map(|(id, state)| {
                if !changed && *state != Subscription::Pending {
                    return None;
                }
                let kind = if sample.devices.is_none() {
                    *state = Subscription::Unavailable;
                    "unavailable"
                } else {
                    let kind = if *state == Subscription::Ready {
                        "changed"
                    } else {
                        "snapshot"
                    };
                    *state = Subscription::Ready;
                    kind
                };
                self.sequence += 1;
                Some((
                    id.clone(),
                    json!({
                        "id": format!("device-use-{}", self.sequence),
                        "at": sample.at,
                        "kind": kind,
                        "devices": sample.devices,
                    }),
                ))
            })
            .collect()
    }
}

struct Watcher {
    stop: Arc<NotificationEvent>,
    sample: Arc<Mutex<Option<Sample>>>,
    worker: JoinHandle<()>,
}

impl Watcher {
    fn start() -> super::Result<Self> {
        let stop = Arc::new(NotificationEvent::new(true)?);
        let changed = NotificationEvent::new(false)?;
        let sample = Arc::new(Mutex::new(None));
        let stop_worker = Arc::clone(&stop);
        let sample_worker = Arc::clone(&sample);
        let worker = thread::Builder::new()
            .name("daozai-device-use".into())
            .spawn(move || {
                watch_registry(CONSENT_STORE, &stop_worker, &changed, &sample_worker);
            })?;
        Ok(Self {
            stop,
            sample,
            worker,
        })
    }

    fn take_sample(&self) -> Option<Sample> {
        self.sample.lock().ok()?.take()
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.signal();
    }
}

struct Key(HKEY);
type RegistryResult<T> = std::result::Result<T, WIN32_ERROR>;

impl Key {
    fn open(parent: HKEY, name: PCWSTR) -> RegistryResult<Self> {
        let mut result = HKEY::default();
        let error = unsafe { RegOpenKeyExW(parent, name, 0, KEY_READ, &mut result) };
        if error.is_ok() {
            Ok(Self(result))
        } else {
            Err(error)
        }
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

fn watch_registry(
    path: PCWSTR,
    stop: &NotificationEvent,
    changed: &NotificationEvent,
    slot: &Mutex<Option<Sample>>,
) {
    let mut recorded = None;
    let mut publish = |devices: Option<Devices>| {
        if recorded.as_ref() != Some(&devices) && !stop.is_signaled() {
            recorded = Some(devices.clone());
            if let Ok(mut latest) = slot.lock() {
                *latest = Some(Sample::new(devices));
            }
        }
    };
    while !stop.is_signaled() {
        if let Ok(key) = Key::open(HKEY_CURRENT_USER, path) {
            let _ = changed.is_signaled();
            while !stop.is_signaled() {
                // 先开始监听再读取，扫描期间的更新也会触发下一轮读取。
                let registered = unsafe {
                    RegNotifyChangeKeyValue(
                        key.0,
                        true,
                        REG_NOTIFY_CHANGE_LAST_SET | REG_NOTIFY_CHANGE_NAME,
                        changed.handle(),
                        true,
                    )
                };
                if !registered.is_ok() {
                    break;
                }
                let Ok(devices) = read_devices(&key, stop) else {
                    break;
                };
                publish(Some(devices));
                let wake = unsafe {
                    WaitForMultipleObjects(&[stop.handle(), changed.handle()], false, INFINITE)
                };
                if wake == WAIT_OBJECT_0 {
                    return;
                }
                if wake.0 != WAIT_OBJECT_0.0 + 1 {
                    break;
                }
            }
        }
        publish(None);
        unsafe {
            WaitForSingleObject(stop.handle(), RETRY_INTERVAL.as_millis() as u32);
        }
    }
}

fn read_devices(key: &Key, stop: &NotificationEvent) -> RegistryResult<Devices> {
    Ok(Devices {
        camera: read_capability(key, w!("webcam"), stop)?,
        microphone: read_capability(key, w!("microphone"), stop)?,
    })
}

fn read_capability(
    parent: &Key,
    device: PCWSTR,
    stop: &NotificationEvent,
) -> RegistryResult<Vec<String>> {
    let key = match Key::open(parent.0, device) {
        Ok(key) => key,
        Err(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut names = BTreeSet::new();
    active_app_names(&key, &mut names, stop)?;
    match Key::open(key.0, w!("NonPackaged")) {
        Ok(key) => active_app_names(&key, &mut names, stop)?,
        Err(ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND) => {}
        Err(error) => return Err(error),
    }
    Ok(names.into_iter().take(64).collect())
}

fn active_app_names(
    key: &Key,
    names: &mut BTreeSet<String>,
    stop: &NotificationEvent,
) -> RegistryResult<()> {
    let mut subkey = [0u16; 256];
    for index in 0.. {
        if stop.is_signaled() {
            return Err(ERROR_CANCELLED);
        }
        let mut length = subkey.len() as u32;
        let status = unsafe {
            RegEnumKeyExW(
                key.0,
                index,
                PWSTR(subkey.as_mut_ptr()),
                &mut length,
                None,
                PWSTR::null(),
                None,
                None,
            )
        };
        if status == ERROR_NO_MORE_ITEMS {
            break;
        }
        if !status.is_ok() {
            return Err(status);
        }
        let name = String::from_utf16_lossy(&subkey[..length as usize]);
        if name.eq_ignore_ascii_case("NonPackaged") {
            continue;
        }
        let relative = PCWSTR(subkey.as_ptr());
        let started = read_timestamp(key, relative, w!("LastUsedTimeStart"))?;
        let stopped = read_timestamp(key, relative, w!("LastUsedTimeStop"))?;
        if started.is_some_and(|time| time > 0) && stopped == Some(0) {
            if let Some(label) = app_label(&name) {
                names.insert(label);
            }
        }
    }
    Ok(())
}

fn read_timestamp(key: &Key, app: PCWSTR, name: PCWSTR) -> RegistryResult<Option<u64>> {
    let mut value = 0u64;
    let mut size = std::mem::size_of::<u64>() as u32;
    let result = unsafe {
        RegGetValueW(
            key.0,
            app,
            name,
            RRF_RT_REG_QWORD,
            None,
            Some((&mut value as *mut u64).cast()),
            Some(&mut size),
        )
    };
    match result {
        ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_UNSUPPORTED_TYPE => Ok(None),
        result if result.is_ok() => {
            Ok((size as usize == std::mem::size_of::<u64>()).then_some(value))
        }
        error => Err(error),
    }
}

fn app_label(key: &str) -> Option<String> {
    // 桌面程序的注册表项以 # 分隔完整路径，插件只接收最后的文件名。
    let name: String = key
        .rsplit(['#', '\\', '/'])
        .next()?
        .trim()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(80)
        .collect();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Registry::{
        RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW, KEY_WRITE, REG_OPTION_NON_VOLATILE,
        REG_QWORD,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    struct TestRegistry(Vec<u16>);

    impl TestRegistry {
        fn set_use(&self, relative: &str, started: u64, stopped: u64) {
            let key_path: Vec<_> = self.0[..self.0.len() - 1]
                .iter()
                .copied()
                .chain(wide(relative))
                .collect();
            let mut handle = HKEY::default();
            unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    PCWSTR(key_path.as_ptr()),
                    0,
                    PCWSTR::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_WRITE,
                    None,
                    &mut handle,
                    None,
                )
                .ok()
                .unwrap();
                let key = Key(handle);
                RegSetValueExW(
                    key.0,
                    w!("LastUsedTimeStart"),
                    0,
                    REG_QWORD,
                    Some(&started.to_ne_bytes()),
                )
                .ok()
                .unwrap();
                RegSetValueExW(
                    key.0,
                    w!("LastUsedTimeStop"),
                    0,
                    REG_QWORD,
                    Some(&stopped.to_ne_bytes()),
                )
                .ok()
                .unwrap();
            }
        }
    }

    impl Drop for TestRegistry {
        fn drop(&mut self) {
            unsafe {
                let _ = RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(self.0.as_ptr()));
            }
        }
    }

    #[test]
    fn consent_store_watch_emits_current_apps_and_changes_without_exposing_paths() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let registry = TestRegistry(wide(&format!(
            "Software\\DaozaiDeviceUseTest-{}-{unique}",
            std::process::id()
        )));
        let camera = "\\webcam\\NonPackaged\\C:#Users#Private#camera.exe";
        registry.set_use(camera, 100, 0);
        registry.set_use("\\webcam\\NonPackaged\\D:#tools#camera.exe", 30, 60);
        registry.set_use("\\microphone\\Example.App_packagePublisher", 200, 0);
        let path = registry.0.clone();
        let sample = Arc::new(Mutex::new(None));
        let stop = Arc::new(NotificationEvent::new(true).unwrap());
        let thread_sample = Arc::clone(&sample);
        let thread_stop = Arc::clone(&stop);
        let changed = NotificationEvent::new(false).unwrap();
        let worker = thread::spawn(move || {
            watch_registry(
                PCWSTR(path.as_ptr()),
                &thread_stop,
                &changed,
                &thread_sample,
            )
        });
        let watcher = Watcher {
            stop,
            sample,
            worker,
        };
        let wait_for = |matches: &dyn Fn(&Devices) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                if let Some(sample) = watcher.take_sample() {
                    if sample.devices.as_ref().is_some_and(matches) {
                        break;
                    }
                }
                assert!(Instant::now() < deadline, "未收到 Windows 注册表变化");
                thread::sleep(Duration::from_millis(5));
            }
        };
        wait_for(&|devices| {
            devices.camera == ["camera.exe"]
                && devices.microphone == ["Example.App_packagePublisher"]
        });
        registry.set_use(camera, 100, 150);
        wait_for(&|devices| {
            devices.camera.is_empty() && devices.microphone == ["Example.App_packagePublisher"]
        });
        watcher.stop.signal();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !watcher.worker.is_finished() {
            assert!(Instant::now() < deadline, "撤销授权后监听线程未停止");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn snapshots_are_delivered_once_to_each_subscriber_and_resume_after_unavailable() {
        let mut monitor = Monitor::default();
        monitor
            .subscribers
            .insert("example.one".into(), Subscription::Pending);
        let unavailable = monitor.deliver(Some(Sample::new(None)));
        assert_eq!(unavailable[0].1["kind"], "unavailable");
        assert!(unavailable[0].1["devices"].is_null());
        assert!(monitor.deliver(None).is_empty());

        let devices = Devices {
            camera: vec!["camera.exe".into()],
            microphone: vec![],
        };
        let first = monitor.deliver(Some(Sample::new(Some(devices.clone()))));
        assert_eq!(first[0].1["kind"], "snapshot");
        assert!(monitor.deliver(Some(Sample::new(Some(devices)))).is_empty());
        monitor
            .subscribers
            .insert("example.two".into(), Subscription::Pending);
        let joined = monitor.deliver(None);
        assert_eq!(joined.len(), 1);
        assert_eq!(joined[0].0, "example.two");
        assert_eq!(joined[0].1["devices"]["camera"], json!(["camera.exe"]));
        monitor.forget("example.one");
        let changed = monitor.deliver(Some(Sample::new(Some(Devices {
            camera: vec![],
            microphone: vec![],
        }))));
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].1["kind"], "changed");
        assert_eq!(changed[0].1["devices"]["camera"], json!([]));
        monitor.forget("example.two");
        assert!(monitor.current.is_none());
    }
}
