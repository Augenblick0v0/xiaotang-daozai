//! 监听已连接且通过 Windows 配对身份核验的 AirPods。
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
struct PairedAirPods {
    key: String,
    session: u64,
    model: u16,
    addresses: Vec<(u64, BluetoothAddressType)>,
    ble_ids: Vec<String>,
}

impl PairedAirPods {
    fn from_targets(key: &str, targets: &[Target]) -> Option<Self> {
        let apple = targets.iter().filter(|target| {
            target.key == key
                && target.endpoint.airpods_model.is_some()
                && target.endpoint.paired_address_type.is_some()
        });
        // 优先使用已验证的经典端点。跨端点关联还需 Windows 设备容器一致。
        let classic = apple.clone().find(|target| {
            !target.endpoint.ble
                && target.endpoint.address.is_some()
                && target.endpoint.paired_address_type == Some(BluetoothAddressType::Public)
        });
        let selected = classic.or_else(|| apple.min_by_key(|target| target.endpoint.ble))?;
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
        (!addresses.is_empty() || !ble_ids.is_empty()).then(|| Self {
            key: key.to_owned(),
            session: selected.session,
            model,
            addresses,
            ble_ids,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Known(usize),
    Resolve,
}

fn address_route(
    groups: &[PairedAirPods],
    address: u64,
    kind: BluetoothAddressType,
) -> Option<Route> {
    let mut matching = groups
        .iter()
        .enumerate()
        .filter(|(_, group)| group.addresses.contains(&(address, kind)));
    match (matching.next(), matching.next()) {
        (Some((index, _)), None) => Some(Route::Known(index)),
        (None, None)
            if is_resolvable_address(address, kind)
                && groups.iter().any(|group| !group.ble_ids.is_empty()) =>
        {
            Some(Route::Resolve)
        }
        _ => None,
    }
}

fn resolved_group(groups: &[PairedAirPods], paired_id: &str, model: u16) -> Option<usize> {
    let mut matching = groups.iter().enumerate().filter(|(_, group)| {
        group
            .ble_ids
            .iter()
            .any(|known| paired_id.eq_ignore_ascii_case(known))
    });
    let (index, group) = matching.next()?;
    (matching.next().is_none() && same_model(group.model, model)).then_some(index)
}

fn read_advertisement(
    groups: &[PairedAirPods],
    args: &BluetoothLEAdvertisementReceivedEventArgs,
) -> Option<(Observation, Route)> {
    // Windows 10 旧版可能不给出地址类型，无法确认时保留未知电量。
    let address = args.BluetoothAddress().ok()?;
    let route = address_route(groups, address, args.BluetoothAddressType().ok()?)?;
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
        let Some(message) = airpods::parse(bytes) else {
            continue;
        };
        let model_matches = match route {
            Route::Known(index) => same_model(groups[index].model, message.model),
            Route::Resolve => groups
                .iter()
                .any(|group| !group.ble_ids.is_empty() && same_model(group.model, message.model)),
        };
        if model_matches {
            return Some((
                Observation {
                    address,
                    model: message.model,
                    batteries: message.batteries,
                    observed: Instant::now(),
                },
                route,
            ));
        }
    }
    None
}

fn resolved_paired_id(operation: &IAsyncOperation<BluetoothLEDevice>) -> Option<String> {
    let device = operation.GetResults().ok()?;
    let paired_id = (|| {
        let info = device.DeviceInformation().ok()?;
        info.Pairing().ok()?.IsPaired().ok()?.then_some(())?;
        Some(info.Id().ok()?.to_string())
    })();
    let _ = device.Close();
    paired_id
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
    model: u16,
    batteries: Batteries,
    observed: Instant,
}

struct Inbox {
    matched: Vec<Option<Observation>>,
    unresolved: Option<Observation>,
}

impl Inbox {
    fn record(&mut self, observation: Observation, route: Route) {
        // 未识别广播不会覆盖已经确认归属的读数。
        let slot = match route {
            Route::Known(index) => &mut self.matched[index],
            Route::Resolve => &mut self.unresolved,
        };
        record_latest(slot, observation);
    }
}

fn record_latest(slot: &mut Option<Observation>, observation: Observation) {
    if slot.is_none_or(|previous| observation.observed >= previous.observed) {
        *slot = Some(observation);
    }
}

struct Watcher {
    native: BluetoothLEAdvertisementWatcher,
    token: EventRegistrationToken,
    latest: Arc<Mutex<Inbox>>,
}

impl Watcher {
    fn start(groups: Vec<PairedAirPods>) -> windows::core::Result<Self> {
        let native = BluetoothLEAdvertisementWatcher::new()?;
        native.SetScanningMode(BluetoothLEScanningMode::Passive)?;
        let latest = Arc::new(Mutex::new(Inbox {
            matched: vec![None; groups.len()],
            unresolved: None,
        }));
        let inbox = latest.clone();
        let handler = TypedEventHandler::<
            BluetoothLEAdvertisementWatcher,
            BluetoothLEAdvertisementReceivedEventArgs,
        >::new(move |_, args| {
            if let Some((observation, route)) = args
                .as_ref()
                .and_then(|args| read_advertisement(&groups, args))
            {
                if let Ok(mut pending) = inbox.lock() {
                    pending.record(observation, route);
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
        groups: &[PairedAirPods],
        unresolved: Option<Observation>,
        now: Instant,
    ) -> Option<(usize, Observation)> {
        let mut accepted = None;
        if let Some(pending) = &self.pending {
            let status = pending.operation.Status().ok();
            if status == Some(AsyncStatus::Started)
                && now.saturating_duration_since(pending.started) < Duration::from_secs(3)
            {
                return None;
            }
            if status == Some(AsyncStatus::Completed) {
                let observation = pending.observation;
                accepted = resolved_paired_id(&pending.operation).and_then(|paired_id| {
                    resolved_group(groups, &paired_id, observation.model)
                        .map(|index| (index, observation))
                });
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
    groups: Vec<PairedAirPods>,
    watcher: Option<Watcher>,
    retry_after: Option<Instant>,
    readings: Vec<Option<Observation>>,
    resolver: Resolver,
}

impl Monitor {
    pub(super) fn update(
        &mut self,
        enabled: bool,
        targets: &[Target],
        devices: &mut [Device],
        stop: &AtomicBool,
        now: Instant,
    ) {
        let enabled = enabled && !stop.load(Ordering::Relaxed);
        let mut groups = Vec::new();
        for device in devices.iter_mut() {
            let group = (enabled && device.connected)
                .then(|| PairedAirPods::from_targets(&device.id, targets))
                .flatten();
            device.airpods_supported = group.is_some();
            groups.extend(group);
        }
        if self.groups != groups {
            *self = Self {
                readings: vec![None; groups.len()],
                groups,
                ..Self::default()
            };
        }
        if self.groups.is_empty() {
            return;
        }
        if self.watcher.as_ref().is_some_and(|watcher| {
            watcher.native.Status().ok() != Some(BluetoothLEAdvertisementWatcherStatus::Started)
        }) {
            self.watcher = None;
            self.resolver = Resolver::default();
            self.readings.fill(None);
        }
        if self.watcher.is_none()
            && self
                .retry_after
                .is_none_or(|retry_after| now >= retry_after)
        {
            self.watcher = Watcher::start(self.groups.clone()).ok();
            self.retry_after = Some(now + Duration::from_secs(10));
        }
        let unresolved = self.watcher.as_ref().and_then(|watcher| {
            let mut inbox = watcher.latest.lock().ok()?;
            for (reading, matched) in self.readings.iter_mut().zip(&mut inbox.matched) {
                if let Some(observation) = matched.take() {
                    record_latest(reading, observation);
                }
            }
            inbox.unresolved.take()
        });
        if let Some((index, observation)) = self.resolver.update(&self.groups, unresolved, now) {
            record_latest(&mut self.readings[index], observation);
        }
        for (group, reading) in self.groups.iter().zip(&mut self.readings) {
            if reading
                .is_some_and(|sample| now.saturating_duration_since(sample.observed) > FRESH_FOR)
            {
                *reading = None;
            }
            let Some(device) = devices
                .iter_mut()
                .find(|device| device.connected && device.id == group.key)
            else {
                continue;
            };
            device.airpods = reading.map(battery_snapshot);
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
    use super::super::super::{state::Endpoint, DeviceKind};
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
        let selected =
            PairedAirPods::from_targets("selected", &[classic, ble, other, unpaired]).unwrap();
        assert_eq!(
            selected.addresses,
            [
                (0x123456789ABC, BluetoothAddressType::Public),
                (0x4123456789AB, BluetoothAddressType::Random),
            ]
        );
        assert_eq!(selected.ble_ids, ["paired-le"]);
        assert!(PairedAirPods::from_targets("not-selected", &[]).is_none());
    }

    #[test]
    fn airpods_monitor_routes_two_paired_sets_without_accepting_a_nearby_set() {
        let left = target("left", "123456789ABC", "left", Some(0x2024), false);
        let mut right = target("right", "123456789ABD", "right", Some(0x2024), false);
        right.key = "right".into();
        let mut left_ble = target("left-le", "4123456789AB", "left", None, true);
        left_ble.key = left.key.clone();
        let mut right_ble = target("right-le", "4123456789AC", "right", None, true);
        right_ble.key = right.key.clone();
        let mut groups = [
            PairedAirPods::from_targets("selected", &[left, left_ble]).unwrap(),
            PairedAirPods::from_targets("right", &[right, right_ble]).unwrap(),
        ];
        let public = BluetoothAddressType::Public;
        assert_eq!(
            address_route(&groups, 0x123456789ABC, public),
            Some(Route::Known(0))
        );
        assert_eq!(
            address_route(&groups, 0x123456789ABD, public),
            Some(Route::Known(1))
        );
        assert_eq!(address_route(&groups, 0x123456789ABE, public), None);
        assert_eq!(address_route(&groups, 0x4123456789AB, public), None);
        assert_eq!(
            address_route(&groups, 0x4123456789AD, BluetoothAddressType::Random),
            Some(Route::Resolve)
        );
        assert_eq!(resolved_group(&groups, "LEFT-LE", 0x2024), Some(0));
        assert_eq!(resolved_group(&groups, "right-le", 0x2024), Some(1));
        assert_eq!(resolved_group(&groups, "nearby-le", 0x2024), None);
        assert_eq!(resolved_group(&groups, "left-le", 0x2014), None);

        groups[1].addresses.push((0x123456789ABC, public));
        groups[1].ble_ids.push("left-le".into());
        assert_eq!(address_route(&groups, 0x123456789ABC, public), None);
        assert_eq!(resolved_group(&groups, "left-le", 0x2024), None);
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
            model: 0x2024,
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
