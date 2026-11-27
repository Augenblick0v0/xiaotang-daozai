//! 只为用户选中的已配对设备监听电量广播。
use super::super::{
    airpods::{self, Batteries, Battery},
    AirPodsBattery, BatteryReading, BatterySource, Device, FRESH_FOR,
};
use super::Target;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use windows::{
    Devices::Bluetooth::{
        Advertisement::{
            BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
            BluetoothLEAdvertisementWatcherStatus, BluetoothLEScanningMode,
        },
        BluetoothAddressType, BluetoothLEDevice,
    },
    Foundation::{AsyncStatus, EventRegistrationToken, IAsyncOperation, TypedEventHandler},
    Storage::Streams::DataReader,
};

#[derive(Clone, Debug, Eq, PartialEq)]
struct Selected {
    key: String,
    session: u64,
    model: u16,
    addresses: Vec<(u64, BluetoothAddressType)>,
    ble_ids: Vec<String>,
}

impl Selected {
    fn from_targets(
        key: &str,
        targets: &[Target],
        configured: Option<&str>,
    ) -> Option<(String, Self)> {
        let apple = targets
            .iter()
            .filter(|target| target.key == key && target.endpoint.airpods_model.is_some());
        // 列表键由最先发现的端点决定，配对偏好独立保存经典地址或 Windows 容器。
        let classic = apple.clone().find(|target| {
            !target.endpoint.ble
                && target.endpoint.address.is_some()
                && target.endpoint.paired_address_type == Some(BluetoothAddressType::Public)
        });
        let selected = classic.or_else(|| {
            apple
                .filter(|target| target.endpoint.container.is_some())
                .min_by_key(|target| target.endpoint.ble)
        })?;
        let container = selected
            .endpoint
            .container
            .as_ref()
            .filter(|id| !id.is_empty())
            .map(|id| format!("container:{}", id.to_ascii_uppercase()));
        let model = selected.endpoint.airpods_model?;
        let mut addresses = Vec::new();
        let mut ble_ids = Vec::new();
        for target in targets
            .iter()
            .filter(|target| target.key == key && target.session == selected.session)
        {
            if target
                .endpoint
                .airpods_model
                .is_some_and(|other| !same_model(model, other))
            {
                return None;
            }
            // 设备组可能沿用历史别名，跨端点关联要求同一个当前 Windows 容器。
            if target.endpoint.id != selected.endpoint.id
                && (selected.endpoint.container.is_none()
                    || target.endpoint.container != selected.endpoint.container)
            {
                continue;
            }
            let Some(kind) = target.endpoint.paired_address_type else {
                continue;
            };
            if kind != BluetoothAddressType::Public && kind != BluetoothAddressType::Random {
                continue;
            }
            if target.endpoint.ble {
                ble_ids.push(target.endpoint.id.clone());
            }
            let Some(address) = target
                .endpoint
                .address
                .as_deref()
                .and_then(|address| u64::from_str_radix(address, 16).ok())
            else {
                continue;
            };
            addresses.push((address, kind));
        }
        addresses.sort_unstable_by_key(|(address, kind)| (*address, kind.0));
        addresses.dedup();
        ble_ids.sort_unstable();
        ble_ids.dedup();
        if addresses.is_empty() && ble_ids.is_empty() {
            return None;
        }
        let saved = configured.filter(|value| {
            container
                .as_ref()
                .is_some_and(|id| id.eq_ignore_ascii_case(value))
                || value
                    .strip_prefix("mac:")
                    .filter(|mac| mac.len() == 12)
                    .and_then(|mac| u64::from_str_radix(mac, 16).ok())
                    .is_some_and(|mac| addresses.contains(&(mac, BluetoothAddressType::Public)))
        });
        let setting_id = saved
            .map(str::to_owned)
            .or_else(|| {
                classic
                    .and_then(|target| target.endpoint.address.as_ref())
                    .map(|mac| format!("mac:{mac}"))
            })
            .or(container)?;
        Some((
            setting_id,
            Self {
                key: key.to_owned(),
                session: selected.session,
                model,
                addresses,
                ble_ids,
            },
        ))
    }

    fn read(
        &self,
        args: &BluetoothLEAdvertisementReceivedEventArgs,
    ) -> Option<(Observation, bool)> {
        // Windows 10 旧版可能不给出地址类型，无法确认时保留未知电量。
        let address = args.BluetoothAddress().ok()?;
        let kind = args.BluetoothAddressType().ok()?;
        let matched = self.addresses.contains(&(address, kind));
        if !matched && (self.ble_ids.is_empty() || !is_resolvable_address(address, kind)) {
            return None;
        }
        let data = args.Advertisement().ok()?.ManufacturerData().ok()?;
        for section in data {
            if section.CompanyId().ok() != Some(airpods::APPLE_COMPANY_ID) {
                continue;
            }
            let buffer = section.Data().ok()?;
            let length = buffer.Length().ok()? as usize;
            let mut bytes = [0; 64];
            let bytes = bytes.get_mut(..length)?;
            DataReader::FromBuffer(&buffer)
                .ok()?
                .ReadBytes(bytes)
                .ok()?;
            if let Some(message) =
                airpods::parse(bytes).filter(|message| same_model(self.model, message.model))
            {
                return Some((
                    Observation {
                        address,
                        batteries: message.batteries,
                        observed: Instant::now(),
                    },
                    matched,
                ));
            }
        }
        None
    }

    fn accepts_resolution(&self, operation: &IAsyncOperation<BluetoothLEDevice>) -> bool {
        let Ok(device) = operation.GetResults() else {
            return false;
        };
        let paired_id = (|| {
            let info = device.DeviceInformation().ok()?;
            info.Pairing().ok()?.IsPaired().ok()?.then_some(())?;
            Some(info.Id().ok()?.to_string())
        })();
        let _ = device.Close();
        paired_id.is_some_and(|id| {
            self.ble_ids
                .iter()
                .any(|known| id.eq_ignore_ascii_case(known))
        })
    }
}

fn same_model(first: u16, second: u16) -> bool {
    // Max USB-C 与第五代各有两个已知型号编码，型号一致仍需单独验证设备归属。
    first == second
        || matches!(
            (first, second),
            (0x201f | 0x202d, 0x201f | 0x202d) | (0x2030 | 0x2036, 0x2030 | 0x2036)
        )
}

fn is_resolvable_address(address: u64, kind: BluetoothAddressType) -> bool {
    // 蓝牙随机地址只有高两位为 01 的一类可由配对端解析。
    kind == BluetoothAddressType::Random && address >> 46 == 1
}

#[derive(Clone, Copy)]
struct Observation {
    address: u64,
    batteries: Batteries,
    observed: Instant,
}

#[derive(Default)]
struct Inbox {
    matched: Option<Observation>,
    unresolved: Option<Observation>,
}

impl Inbox {
    fn record(&mut self, observation: Observation, matched: bool) {
        // 未识别广播不会覆盖已经确认归属的读数。
        let slot = if matched {
            &mut self.matched
        } else {
            &mut self.unresolved
        };
        if slot.is_none_or(|previous| observation.observed >= previous.observed) {
            *slot = Some(observation);
        }
    }
}

struct Watcher {
    native: BluetoothLEAdvertisementWatcher,
    token: EventRegistrationToken,
    latest: Arc<Mutex<Inbox>>,
}

impl Watcher {
    fn start(selected: Selected) -> windows::core::Result<Self> {
        let native = BluetoothLEAdvertisementWatcher::new()?;
        native.SetScanningMode(BluetoothLEScanningMode::Passive)?;
        let latest = Arc::new(Mutex::new(Inbox::default()));
        let inbox = latest.clone();
        let handler = TypedEventHandler::<
            BluetoothLEAdvertisementWatcher,
            BluetoothLEAdvertisementReceivedEventArgs,
        >::new(move |_, args| {
            if let Some((observation, matched)) = args.as_ref().and_then(|args| selected.read(args))
            {
                if let Ok(mut pending) = inbox.lock() {
                    pending.record(observation, matched);
                }
            }
            Ok(())
        });
        let token = native.Received(&handler)?;
        let watcher = Self {
            native,
            token,
            latest,
        };
        watcher.native.Start()?;
        Ok(watcher)
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let _ = self.native.RemoveReceived(self.token);
        let _ = self.native.Stop();
    }
}

struct PendingResolution {
    observation: Observation,
    operation: IAsyncOperation<BluetoothLEDevice>,
    started: Instant,
}

impl Drop for PendingResolution {
    fn drop(&mut self) {
        let _ = self.operation.Cancel();
    }
}

#[derive(Default)]
struct Resolver {
    pending: Option<PendingResolution>,
    retry_after: Option<Instant>,
}

impl Resolver {
    fn update(
        &mut self,
        selected: &Selected,
        unresolved: Option<Observation>,
        now: Instant,
    ) -> Option<Observation> {
        let mut accepted = None;
        if let Some(pending) = &self.pending {
            let status = pending.operation.Status().ok();
            if status == Some(AsyncStatus::Started)
                && now.saturating_duration_since(pending.started) < Duration::from_secs(3)
            {
                return None;
            }
            if status == Some(AsyncStatus::Completed)
                && selected.accepts_resolution(&pending.operation)
            {
                accepted = Some(pending.observation);
            }
            self.pending = None;
        }

        let Some(observation) = unresolved else {
            return accepted;
        };
        if self
            .retry_after
            .is_none_or(|retry_after| now >= retry_after)
        {
            self.retry_after = Some(now + Duration::from_secs(5));
            if let Ok(operation) =
                BluetoothLEDevice::FromBluetoothAddressWithBluetoothAddressTypeAsync(
                    observation.address,
                    BluetoothAddressType::Random,
                )
            {
                self.pending = Some(PendingResolution {
                    observation,
                    operation,
                    started: now,
                });
            }
        }
        accepted
    }
}

#[derive(Default)]
pub(super) struct Monitor {
    selected: Option<Selected>,
    watcher: Option<Watcher>,
    retry_after: Option<Instant>,
    reading: Option<Observation>,
    resolver: Resolver,
}

impl Monitor {
    pub(super) fn update(
        &mut self,
        configured: Option<&str>,
        targets: &[Target],
        devices: &mut [Device],
        stop: &AtomicBool,
        now: Instant,
    ) {
        let mut selected = None;
        let mut matched = 0;
        for device in devices.iter_mut().filter(|device| device.connected) {
            device.airpods_target = Selected::from_targets(&device.id, targets, configured).map(
                |(setting_id, group)| {
                    if configured == Some(setting_id.as_str()) {
                        matched += 1;
                        selected = Some(group);
                    }
                    setting_id
                },
            );
        }
        if matched != 1 || stop.load(Ordering::Relaxed) {
            selected = None;
        }
        if self.selected != selected {
            *self = Self {
                selected,
                ..Self::default()
            };
        }
        let Some(selected) = &self.selected else {
            return;
        };
        if self.watcher.as_ref().is_some_and(|watcher| {
            watcher.native.Status().ok() != Some(BluetoothLEAdvertisementWatcherStatus::Started)
        }) {
            self.watcher = None;
            self.resolver = Resolver::default();
            self.reading = None;
        }
        if self.watcher.is_none()
            && self
                .retry_after
                .is_none_or(|retry_after| now >= retry_after)
        {
            self.watcher = Watcher::start(selected.clone()).ok();
            self.retry_after = Some(now + Duration::from_secs(10));
        }
        let inbox = self
            .watcher
            .as_ref()
            .and_then(|watcher| {
                let mut inbox = watcher.latest.lock().ok()?;
                Some(std::mem::take(&mut *inbox))
            })
            .unwrap_or_default();
        let resolved = self.resolver.update(selected, inbox.unresolved, now);
        self.reading = [self.reading, inbox.matched, resolved]
            .into_iter()
            .flatten()
            .filter(|sample| now.saturating_duration_since(sample.observed) <= FRESH_FOR)
            .max_by_key(|sample| sample.observed);
        if let Some(device) = devices
            .iter_mut()
            .find(|device| device.connected && device.id == selected.key)
        {
            device.airpods = self.reading.map(battery_snapshot);
            if let Some(reading) = device.airpods.as_ref().and_then(summary) {
                if device.reading.as_ref().is_none_or(|reading| {
                    now.saturating_duration_since(reading.observed) > FRESH_FOR
                }) {
                    device.battery = Some(reading.percent);
                    device.reading = Some(reading.clone());
                }
            }
        }
    }
}

fn battery_snapshot(sample: Observation) -> AirPodsBattery {
    let read = |part: Option<Battery>| {
        part.map(|part| {
            let mut reading = BatteryReading::new(
                part.percent,
                BatterySource::AirPods,
                sample.observed,
                Some(part.charging),
            );
            reading.approximate = true;
            reading
        })
    };
    let parts = sample.batteries;
    AirPodsBattery {
        left: read(parts.left),
        right: read(parts.right),
        case: read(parts.case),
        headset: read(parts.headset),
    }
}

fn summary(reading: &AirPodsBattery) -> Option<&BatteryReading> {
    reading.headset.as_ref().or_else(|| {
        [reading.left.as_ref(), reading.right.as_ref()]
            .into_iter()
            .flatten()
            .min_by_key(|part| part.percent)
    })
}

#[cfg(test)]
mod tests {
    use super::super::super::{
        state::{Endpoint, State},
        DeviceKind,
    };
    use super::*;

    fn target(id: &str, address: &str, container: &str, model: Option<u16>, ble: bool) -> Target {
        Target {
            key: "selected".into(),
            session: 5,
            endpoint: Endpoint {
                id: id.into(),
                address: Some(address.into()),
                container: Some(container.into()),
                name: id.into(),
                kind: DeviceKind::EarbudsStem,
                ble,
                airpods_model: model,
                paired_address_type: Some(if ble {
                    BluetoothAddressType::Random
                } else {
                    BluetoothAddressType::Public
                }),
            },
        }
    }

    #[test]
    fn airpods_monitor_requires_paired_identity_and_shared_current_container() {
        let classic = target("classic", "123456789ABC", "same", Some(0x2024), false);
        let ble = target("paired-le", "4123456789AB", "same", None, true);
        let other = target("other-le", "4123456789AC", "different", None, true);
        let mut unpaired = target("unpaired", "4123456789AD", "same", None, true);
        unpaired.endpoint.paired_address_type = None;
        let (_, selected) =
            Selected::from_targets("selected", &[classic, ble, other, unpaired], None).unwrap();
        assert_eq!(
            selected.addresses,
            [
                (0x123456789ABC, BluetoothAddressType::Public),
                (0x4123456789AB, BluetoothAddressType::Random),
            ]
        );
        assert_eq!(selected.ble_ids, ["paired-le"]);
        assert!(Selected::from_targets("not-selected", &[], None).is_none());
    }

    #[test]
    fn airpods_monitor_saved_selection_survives_a_different_endpoint_discovery_order() {
        let classic = target("classic", "123456789ABC", "same", Some(0x2024), false).endpoint;
        let ble = target("paired-le", "4123456789AB", "same", Some(0x2024), true).endpoint;
        let now = Instant::now();
        let mut state = State::default();
        state.discover(vec![ble.clone()], now);
        let targets = state.targets();
        let transient = targets[0].key.clone();
        let (fallback, _) = Selected::from_targets(&transient, &targets, Some(&transient)).unwrap();
        assert_eq!(fallback, "container:SAME");

        let endpoints = vec![classic, ble];
        state.discover(endpoints.clone(), now);
        let (saved, _) = Selected::from_targets(&transient, &state.targets(), None).unwrap();
        assert_eq!(saved, "mac:123456789ABC");

        let mut restarted = State::default();
        restarted.discover(endpoints, now);
        let targets = restarted.targets();
        let key = &targets[0].key;
        assert_ne!(key, &transient);
        assert_eq!(
            Selected::from_targets(key, &targets, Some(&saved))
                .unwrap()
                .0,
            saved
        );
        assert_eq!(
            Selected::from_targets(key, &targets, Some(&fallback))
                .unwrap()
                .0,
            fallback
        );
    }

    #[test]
    fn airpods_monitor_resolves_only_private_addresses_supported_by_pairing() {
        let random = BluetoothAddressType::Random;
        assert!(is_resolvable_address(0x4123456789AB, random));
        assert!(!is_resolvable_address(0x0123456789AB, random));
        assert!(!is_resolvable_address(0xC123456789AB, random));
        assert!(!is_resolvable_address(
            0x4123456789AB,
            BluetoothAddressType::Public
        ));
    }

    #[test]
    fn airpods_monitor_accepts_only_equivalent_model_codes() {
        assert!(same_model(0x201f, 0x202d));
        assert!(same_model(0x2036, 0x2030));
        assert!(!same_model(0x200a, 0x202d));
        assert!(!same_model(0x2014, 0x2024));
    }

    #[test]
    fn airpods_monitor_reports_available_parts_and_excludes_case_from_summary() {
        let sample = Observation {
            address: 0x123456789ABC,
            batteries: Batteries {
                case: Some(Battery {
                    percent: 20,
                    charging: true,
                }),
                ..Batteries::default()
            },
            observed: Instant::now(),
        };
        assert!(summary(&battery_snapshot(sample)).is_none());
        let sample = Observation {
            batteries: Batteries {
                left: Some(Battery {
                    percent: 70,
                    charging: false,
                }),
                right: Some(Battery {
                    percent: 40,
                    charging: false,
                }),
                ..sample.batteries
            },
            ..sample
        };
        let parts = battery_snapshot(sample);
        assert_eq!(parts.case.as_ref().unwrap().charging, Some(true));
        let lowest_earbud = summary(&parts).unwrap();
        assert_eq!(lowest_earbud.percent, 40);
        assert!(lowest_earbud.approximate);
    }
}
