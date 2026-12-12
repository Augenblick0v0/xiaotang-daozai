//! 独立于 USB 枚举查询电量。每个查询的回包只归入发起查询时的设备记录。
use super::compat::{builtin_receivers, BatteryProtocol, Package};
use super::{usb_battery_protocols, BatteryReading, BatterySource, Device, DeviceKind, FRESH_FOR};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        mpsc::{self, Receiver, TryRecvError},
        Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const MAX_READS: usize = 4;
const POLL_INTERVAL: Duration = Duration::from_secs(60);
const RETRY_INTERVAL: Duration = Duration::from_secs(20);

type Read = fn(&str, BatteryProtocol) -> Option<(u8, Option<bool>)>;

// 页面启停也不能让同一个物理实例同时收发两组请求。
static ACTIVE_READS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

pub(super) fn is_reading(id: &str) -> bool {
    ACTIVE_READS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .contains(id)
}

struct ReadSlot(String);

impl ReadSlot {
    fn acquire(id: &str) -> Option<Self> {
        let mut active = ACTIVE_READS
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if active.len() >= MAX_READS || active.contains(id) {
            return None;
        }
        active.insert(id.to_owned());
        Some(Self(id.to_owned()))
    }
}

impl Drop for ReadSlot {
    fn drop(&mut self) {
        ACTIVE_READS
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.0);
    }
}

/// 只有能确认设备类型的协议才提供图标。
fn native_icon_kind(protocol: BatteryProtocol, id: &str) -> Option<DeviceKind> {
    use BatteryProtocol::*;
    match protocol {
        CompXKeyboard => Some(DeviceKind::Keyboard),
        Haute4ds => Some(DeviceKind::Gamepad),
        InphicIn10 | EndgameXm2we | MouseFeature83 | Vaxee4k | MchoseM7Ultra | MchoseA5ProMax | MchoseA5Ultra
        | AlienwareAw610m => {
            Some(DeviceKind::Mouse)
        }
        HyperXCloudIiCore | HyperXCloudIiiS | HyperXCloudAlpha2 | SteelSeriesNova7 | SteelSeriesNovaElite => {
            Some(DeviceKind::Headphones)
        }
        CompX => match id.strip_prefix("usb:USB\\")?.split_once('\\')?.0 {
            "VID_373B&PID_11D9" | "VID_373B&PID_1278" => Some(DeviceKind::Mouse),
            _ => None,
        },
        LogitechHidpp20 => None,
    }
}

struct Target {
    protocol: BatteryProtocol,
    next_read: Instant,
    task: Option<Receiver<Option<BatteryReading>>>,
    reading: Option<BatteryReading>,
}

impl Target {
    fn new(protocol: BatteryProtocol, now: Instant) -> Self {
        Self {
            protocol,
            next_read: now,
            task: None,
            reading: None,
        }
    }

    fn collect(&mut self, now: Instant) {
        let Some(task) = &self.task else { return };
        let result = match task.try_recv() {
            Ok(reading) => reading,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => None,
        };
        self.task = None;
        self.next_read = now
            + if result.is_some() {
                POLL_INTERVAL
            } else {
                RETRY_INTERVAL
            };
        self.reading = result;
    }
}

pub(super) struct Poller {
    targets: BTreeMap<String, Target>,
    read: Read,
}

impl Poller {
    pub(super) fn new() -> Self {
        Self {
            targets: BTreeMap::new(),
            read: usb_battery_protocols::read,
        }
    }

    pub(super) fn sync(
        &mut self,
        devices: &[Device],
        pack: Option<&Package>,
        now: Instant,
        enhancement_available: bool,
    ) {
        let mut previous = std::mem::take(&mut self.targets);
        for device in devices {
            let Some(hardware) = device
                .id
                .strip_prefix("usb:USB\\")
                .and_then(|instance| instance.split_once('\\'))
                .map(|(hardware, _)| hardware)
            else {
                continue;
            };
            let protocol = if hardware == "VID_054C&PID_0CE6" {
                // 枚举已校验过该物理实例是 Haute 4DS，原装有线手柄不会进入此处。
                Some(BatteryProtocol::Haute4ds)
            } else {
                builtin_receivers()
                    .battery_protocol(hardware)
                    .or_else(|| pack?.battery_protocol(hardware))
            };
            let Some(protocol) = protocol else { continue };
            // FA65 是共用接收器。增强组件已经按本体报告区分了其他型号，优先让它采集。
            if enhancement_available && protocol == BatteryProtocol::InphicIn10 {
                continue;
            }
            let target = previous
                .remove(&device.id)
                .filter(|old| old.protocol == protocol)
                .unwrap_or_else(|| Target::new(protocol, now));
            self.targets.insert(device.id.clone(), target);
        }
    }

    pub(super) fn target_ids(&self) -> impl Iterator<Item = &str> {
        self.targets.keys().map(String::as_str)
    }

    pub(super) fn invalidate(&mut self, id: &str) {
        if let Some(target) = self.targets.get_mut(id) {
            *target = Target::new(target.protocol, Instant::now());
        }
    }

    pub(super) fn poll(
        &mut self,
        devices: &mut [Device],
        now: Instant,
        blocked: impl Fn(&str) -> bool,
    ) {
        for device in devices {
            if let Some(target) = self.targets.get_mut(&device.id) {
                target.collect(now);
                device.reading = target
                    .reading
                    .as_ref()
                    .filter(|reading| now.saturating_duration_since(reading.observed) <= FRESH_FOR)
                    .cloned();
                device.battery = device.reading.as_ref().map(|reading| reading.percent);
                device.receiver_icon_kind = device
                    .receiver_icon_kind
                    .or_else(|| native_icon_kind(target.protocol, &device.id));
                if target.task.is_none() && now >= target.next_read && !blocked(&device.id) {
                    let Some(slot) = ReadSlot::acquire(&device.id) else {
                        continue;
                    };
                    let (tx, rx) = mpsc::channel();
                    let (protocol, read) = (target.protocol, self.read);
                    let worker = thread::Builder::new()
                        .name("daozai-usb-battery".into())
                        .spawn(move || {
                            let reading = read(&slot.0, protocol)
                                .filter(|(percent, _)| *percent <= 100)
                                .map(|(percent, charging)| {
                                    BatteryReading::new(
                                        percent,
                                        BatterySource::UsbReceiver,
                                        Instant::now(),
                                        charging,
                                    )
                                });
                            let _ = tx.send(reading);
                            drop(slot);
                        });
                    if worker.is_ok() {
                        target.task = Some(rx);
                    } else {
                        target.next_read = now + RETRY_INTERVAL;
                    }
                }
            } else {
                device.battery = None;
                device.reading = None;
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn native_receiver_fixture(hardware: &str, level: u8) -> Device {
    let now = Instant::now();
    let id = format!(r"usb:USB\{hardware}\FIXTURE");
    let mut device = Device {
        name: builtin_receivers().receiver_name(hardware).unwrap().into(),
        id: id.clone(),
        kind: DeviceKind::Receiver24G,
        ..Device::default()
    };
    let mut battery = Poller::new();
    battery.sync(std::slice::from_ref(&device), None, now, false);
    let (tx, rx) = mpsc::channel();
    battery.targets.get_mut(&id).unwrap().task = Some(rx);
    tx.send(Some(BatteryReading::new(
        level, BatterySource::UsbReceiver, now, Some(false),
    ))).unwrap();
    battery.poll(std::slice::from_mut(&mut device), now, |_| true);
    device
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_mapping_enables_battery_and_unplug_discards_previous_read() {
        let mut devices = vec![Device {
            id: r"usb:USB\VID_3554&PID_F58A\RECEIVER".into(),
            ..Default::default()
        }];
        let package = Package::parse(
            br#"{
            "id":"daozai.wireless-receivers","api_version":2,"version":"1.1.0",
            "receivers":[{"vid":"3554","pid":"F58A","name":"VXE R1","battery_protocol":"compx"}]
        }"#,
        )
        .unwrap();
        let id = devices[0].id.clone();
        let now = Instant::now();
        let mut battery = Poller::new();
        battery.read = |_, _| None;
        battery.sync(&devices, None, now, false);
        assert!(battery.targets.is_empty());
        battery.sync(&devices, Some(&package), now, false);
        let (tx, rx) = mpsc::channel();
        battery.targets.get_mut(&id).unwrap().task = Some(rx);
        tx.send(Some(BatteryReading::new(
            0,
            BatterySource::UsbReceiver,
            now,
            Some(false),
        )))
        .unwrap();
        battery.poll(&mut devices, now, |_| false);
        assert_eq!(devices[0].battery, Some(0));
        let (late_tx, late_rx) = mpsc::channel();
        battery.targets.get_mut(&id).unwrap().task = Some(late_rx);
        battery.sync(&[], Some(&package), now, false);
        battery.sync(&devices, Some(&package), now, false);
        assert!(late_tx.send(None).is_err());
        battery.poll(&mut devices, now, |_| false);
        assert_eq!(devices[0].battery, None);
        battery.sync(&devices, None, now, false);
        assert!(battery.targets.is_empty());
    }

    #[test]
    fn mchose_mouse_and_keyboard_report_independent_levels_without_a_plugin() {
        for (hardware, level, icon) in [
            ("VID_3837&PID_100C", 80, DeviceKind::Mouse),
            ("VID_41E4&PID_2001", 76, DeviceKind::Keyboard),
        ] {
            let device = native_receiver_fixture(hardware, level);
            assert_eq!(device.icon_kind(), icon);
            assert_eq!(device.battery, Some(level));
            assert_eq!(device.reading.unwrap().source, BatterySource::UsbReceiver);
        }
    }

    #[test]
    fn native_receiver_icons_survive_without_fresh_battery() {
        use DeviceKind::{Headphones, Keyboard, Mouse, Receiver24G};
        let now = Instant::now();
        let mut battery = Poller::new();
        let mut devices: Vec<_> = [
            "VID_258A&PID_01BB",
            "VID_373B&PID_11D9",
            "VID_373B&PID_1278",
            "VID_046D&PID_C547",
            "VID_046D&PID_C548",
        ].iter().map(|id| Device {
            id: format!(r"usb:USB\{id}\FIXTURE"),
            kind: Receiver24G,
            ..Default::default()
        }).collect();
        // Resolve the real host catalog, then pass results through Poller::poll,
        // the same dispatch that feeds list, detail, and resident rendering.
        battery.sync(&devices, None, now, false);
        for (device, level) in devices.iter().zip([Some(50), Some(95), Some(0), Some(63), None]) {
            if let Some(level) = level {
                let (tx, rx) = mpsc::channel();
                battery.targets.get_mut(&device.id).unwrap().task = Some(rx);
                tx.send(Some(BatteryReading::new(level, BatterySource::UsbReceiver, now, Some(level == 50)))).unwrap();
            } else {
                assert!(!battery.targets.contains_key(&device.id));
            }
        }
        battery.poll(&mut devices, now, |_| true);
        for (device, (level, icon)) in devices.iter().zip([
            (Some(50), Keyboard),
            (Some(95), Mouse),
            (Some(0), Mouse),
            (Some(63), Receiver24G),
            (None, Receiver24G),
        ]) {
            assert_eq!(device.kind, Receiver24G);
            assert_eq!(device.battery, level);
            assert_eq!(device.icon_kind(), icon, "{}", device.id);
        }
        assert_eq!(devices[0].reading.as_ref().unwrap().charging, Some(true));

        battery.poll(&mut devices, now + FRESH_FOR + Duration::from_secs(1), |_| true);
        assert!(devices.iter().all(|device| device.battery.is_none()));
        assert_eq!(
            devices.iter().map(Device::icon_kind).collect::<Vec<_>>(),
            [Keyboard, Mouse, Mouse, Receiver24G, Receiver24G],
        );

        assert_eq!(native_icon_kind(BatteryProtocol::HyperXCloudIiiS, ""), Some(Headphones));
        assert_eq!(native_icon_kind(BatteryProtocol::CompX, r"usb:USB\VID_FFFF&PID_0001\FIXTURE"), None);
    }

    #[test]
    fn aw610m_uses_its_own_protocol_even_with_legacy_compatibility_entries() {
        let device = Device {
            id: r"usb:USB\VID_0461&PID_4EC0\FIXTURE".into(),
            kind: DeviceKind::Receiver24G,
            ..Default::default()
        };
        let expected = builtin_receivers().battery_protocol("VID_0461&PID_4EC0")
            .expect("AW610M 应有内置电量协议");
        assert_eq!(expected, BatteryProtocol::AlienwareAw610m);
        let mut poller = Poller::new();
        let now = Instant::now();
        poller.sync(std::slice::from_ref(&device), None, now, false);
        assert_eq!(poller.targets[&device.id].protocol, expected);
        for old_protocol in ["compx", "mouse-feature-83"] {
            let manifest = format!(r#"{{
                "id":"daozai.wireless-receivers","api_version":2,"version":"1.5.14",
                "receivers":[{{"vid":"0461","pid":"4EC0","name":"Alienware AW610M","battery_protocol":"{old_protocol}"}}]
            }}"#);
            let pack = Package::parse(manifest.as_bytes()).unwrap();
            poller.sync(std::slice::from_ref(&device), Some(&pack), now, true);
            assert_eq!(poller.targets[&device.id].protocol, expected);
        }
    }

    #[test]
    fn usb_battery_keeps_shared_fa65_with_its_existing_enhanced_reader() {
        let devices = [Device {
            id: r"usb:USB\VID_1D57&PID_FA65\RECEIVER".into(),
            ..Device::default()
        }];
        let mut battery = Poller::new();
        let now = Instant::now();
        battery.sync(&devices, None, now, false);
        assert_eq!(battery.target_ids().count(), 1);
        battery.sync(&devices, None, now, true);
        assert_eq!(battery.target_ids().count(), 0);
        battery.sync(&devices, None, now, false);
        assert_eq!(battery.target_ids().count(), 1);
    }

    #[test]
    fn usb_battery_slot_stays_reserved_until_the_old_query_exits() {
        let id = r"usb:USB\VID_3554&PID_F58A\SLOT";
        let previous = ReadSlot::acquire(id).unwrap();
        assert!(ReadSlot::acquire(id).is_none());
        assert!(ReadSlot::acquire(r"usb:USB\VID_3554&PID_F58A\OTHER").is_some());
        drop(previous);
        assert!(ReadSlot::acquire(id).is_some());
    }
}
