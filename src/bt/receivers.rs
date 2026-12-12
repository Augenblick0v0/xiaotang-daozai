//! 已识别的 2.4G USB 接收器。拔插查询独立于蓝牙枚举。
use super::compat::{builtin_receivers, Package, Store};
use super::{halo_worker, usb_battery, usb_hid, BatteryReading, BatterySource, Device, DeviceKind};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender, TrySendError},
        Arc,
    },
    time::{Duration, Instant},
};
use windows::{
    core::{w, GUID, PCWSTR},
    Win32::Devices::{
        DeviceAndDriverInstallation::*,
        Properties::{
            DEVPKEY_Device_BusReportedDeviceDesc, DEVPKEY_Device_LastArrivalDate, DEVPROPTYPE,
            DEVPROP_TYPE_FILETIME, DEVPROP_TYPE_STRING,
        },
    },
};

const GUID_DEVINTERFACE_USB_DEVICE: GUID = GUID::from_u128(0xa5dcbf10_6530_11d2_901f_00c04fb951ed);
const GANSS_GS3104T_PRO_RECEIVER: &str = "GANSS GS3104T Pro 2.4G 接收器";
const GANSS_ES101T_RECEIVER: &str = "GANSS ES101T 2.4G 接收器";
const SONIX_024F_RECEIVER: &str = "Sonix 2.4G 键盘接收器";
const NUT108_RECEIVER: &str = "维咖 NUT108 2.4G 接收器";

fn shared_receiver_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [
        "共用", "通用", "键鼠", "套装", "combo", "shared", "unifying", " bolt ",
        " omni ", "slipstream",
    ]
    .iter()
    .any(|part| name.contains(part))
        || (name.contains("keyboard") && name.contains("mouse"))
        || (name.contains("键盘") && name.contains("鼠标"))
}

fn named_device_kind(name: &str) -> Option<DeviceKind> {
    if shared_receiver_name(name) {
        return None;
    }
    let normalized = name.to_ascii_lowercase();
    let mut words = normalized.split_whitespace();
    if matches!(words.next(), Some("razer" | "雷蛇")) {
        match words.next() {
            Some("viper" | "basilisk" | "deathadder" | "naga" | "orochi" | "cobra" | "mamba"
                | "lancehead" | "atheris" | "ouroboros") => return Some(DeviceKind::Mouse),
            Some("blackshark" | "barracuda" | "kraken" | "nari") => {
                return Some(DeviceKind::Headphones);
            }
            Some("blackwidow" | "deathstalker") => return Some(DeviceKind::Keyboard),
            _ => {}
        }
    }
    match super::device_kind(name, false, None) {
        DeviceKind::Other | DeviceKind::Phone => None,
        kind => Some(kind),
    }
}

fn receiver_snapshot(
    pack: Option<&Package>,
    instances: impl IntoIterator<Item = impl AsRef<str>>,
) -> Vec<Device> {
    receiver_snapshot_with_metadata(pack, instances, usb_product_name, usb_hid::receiver_kind)
}

fn receiver_snapshot_with_metadata(
    pack: Option<&Package>,
    instances: impl IntoIterator<Item = impl AsRef<str>>,
    product_name: impl Fn(&str) -> Option<String>,
    hid_kind: impl Fn(&str) -> Option<DeviceKind>,
) -> Vec<Device> {
    let builtin = builtin_receivers();
    let mut devices: Vec<_> = instances
        .into_iter()
        .filter_map(|instance| {
            let instance = instance.as_ref().to_ascii_uppercase();
            let (hardware, serial_or_path) = instance.strip_prefix("USB\\")?.split_once('\\')?;
            if serial_or_path.is_empty() || serial_or_path.contains('\\') {
                return None;
            }
            // 只匹配完整 USB 设备的硬件 ID，复合设备的 MI_* 子接口不会单独出现。
            let is_haute_4ds = hardware == "VID_054C&PID_0CE6";
            let name = if is_haute_4ds {
                if !super::usb_battery_protocols::haute_4ds_present(&instance) {
                    return None;
                }
                "DualSense（Haute 4DS）"
            } else if hardware == "VID_342D&PID_E554" {
                // NUT108 有线和 2.4G 使用同一个 ID，产品字符串明确区分连接方式。
                let product = product_name(&instance)?;
                if !product.trim().eq_ignore_ascii_case("NUT108 2.4G WIRELESS") {
                    return None;
                }
                NUT108_RECEIVER
            } else if hardware == "VID_05AC&PID_024F" {
                // 苹果有线键盘也使用这个 ID，只接纳已核对的无线产品名。
                let product = product_name(&instance)?;
                let product = product.trim();
                if product.eq_ignore_ascii_case("GS3104T-PRO 2.4G") {
                    GANSS_GS3104T_PRO_RECEIVER
                } else if product.eq_ignore_ascii_case("ES101T 2.4G") {
                    GANSS_ES101T_RECEIVER
                } else if product.eq_ignore_ascii_case("2.4G Dongle") {
                    SONIX_024F_RECEIVER
                } else if product.eq_ignore_ascii_case("2.4G Wireless Receiver") {
                    "2.4G 键盘接收器"
                } else {
                    return None;
                }
            } else {
                let listed = builtin
                    .receiver_name(hardware)
                    .or_else(|| pack?.receiver_name(hardware))?;
                let read_product = || {
                    product_name(&instance)
                        .unwrap_or_default()
                        .trim()
                        .to_ascii_lowercase()
                };
                match hardware {
                    "VID_0C45&PID_FEF9" if read_product() == "x87 v2" => {
                        "前行者 X87 V2 2.4G 接收器"
                    }
                    "VID_0C45&PID_FEFA" if read_product() == "eweadn x87" => {
                        "前行者 X87 V2 (1K) 2.4G 接收器"
                    }
                    "VID_04F3&PID_026F" => match read_product().as_str() {
                        "mbf1000 pro" | "mofii mbf1000 pro" => "魔比风 MBF1000 Pro",
                        "x23 pro" | "eweadn x23 pro" => "前行者 X23 Pro 无线接收器",
                        _ => "04F3:026F 2.4G 鼠标接收器",
                    },
                    "VID_3554&PID_FB3E" => match read_product().as_str() {
                        "vgn y2 pro+" => "VGN Y2 Pro+ 2.4G 接收器",
                        "vgn dragonfly f2 pro max" | "vgn f2 pro max" => "VGN 蜻蜓 F2 Pro Max 2.4G 接收器",
                        _ => "VGN 2.4G 鼠标接收器",
                    },
                    "VID_3837&PID_1014" => match read_product().as_str() {
                        "mchose k7 v2 ultra+" => "迈从 K7 V2 Ultra+ 2.4G 接收器",
                        "mchose a7 v3 ultra+" => "迈从 A7 V3 Ultra+ 2.4G 接收器",
                        _ => "迈从 2.4G 接收器",
                    },
                    "VID_3837&PID_1015" => {
                        let product = read_product();
                        match product.trim_end_matches(" 2.4g") {
                            "mchose k87 v3" => "迈从 K87 V3 2.4G 接收器",
                            "mchose g87 v3" => "迈从 G87 V3 2.4G 接收器",
                            "mchose g98 v3" => "迈从 G98 V3 2.4G 接收器",
                            _ => "迈从 2.4G 键盘接收器",
                        }
                    }
                    "VID_3837&PID_1018" => match read_product().as_str() {
                        "mchose a7 v3 ultra+" => "迈从 A7 V3 Ultra+ 2.4G 接收器",
                        "mchose a7 v3 pro" => "迈从 A7 V3 Pro 2.4G 接收器",
                        "mchose k5 ultra" => "迈从 K5 Ultra 2.4G 接收器",
                        "mchose k7 v2 ultra+" => "迈从 K7 V2 Ultra+ 2.4G 接收器",
                        _ => listed,
                    },
                    "VID_258A&PID_01BB" => match read_product().trim_end_matches(" 2.4g") {
                        "rk r87 pro" => "RK R87 Pro 2.4G 接收器",
                        "mchose g98 pro" => "迈从 G98 Pro 2.4G 接收器",
                        _ => listed,
                    },
                    "VID_046D&PID_C53F" => match read_product().as_str() {
                        "hw098sc-2" | "bow hw098sc-2" | "航世 hw098sc-2" => "航世 HW098SC-2 2.4G 接收器",
                        _ => listed,
                    },
                    _ => listed,
                }
            };
            let receiver_icon_kind = named_device_kind(name)
                .or_else(|| product_name(&instance).as_deref().and_then(named_device_kind))
                .or_else(|| {
                    if shared_receiver_name(name) { None } else { hid_kind(&instance) }
                });
            Some(Device {
                id: format!("usb:{instance}"),
                name: name.into(),
                kind: if is_haute_4ds { DeviceKind::Gamepad } else { DeviceKind::Receiver24G },
                receiver_icon_kind,
                ..Default::default()
            })
        })
        .collect();
    devices.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    devices.dedup_by(|a, b| a.id == b.id);
    devices
}

fn present_usb_instances() -> Option<Vec<String>> {
    const FLAGS: u32 = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
    // 拔插发生在查询长度和读取之间时，PnP 可能要求扩大缓冲区。
    for _ in 0..3 {
        let mut size = 0;
        if unsafe { CM_Get_Device_ID_List_SizeW(&mut size, w!("USB"), FLAGS) } != CR_SUCCESS {
            return None;
        }
        let mut buffer = vec![0; size as usize];
        match unsafe { CM_Get_Device_ID_ListW(w!("USB"), &mut buffer, FLAGS) } {
            CR_SUCCESS => {
                let ids = buffer
                    .split(|&ch| ch == 0)
                    .take_while(|id| !id.is_empty())
                    .map(String::from_utf16_lossy)
                    .collect();
                return Some(ids);
            }
            CR_BUFFER_SMALL => continue,
            _ => return None,
        }
    }
    None
}

fn locate_usb_node(instance: &str) -> Option<u32> {
    let instance: Vec<_> = instance.encode_utf16().chain([0]).collect();
    let mut node = 0;
    let result = unsafe {
        CM_Locate_DevNodeW(
            &mut node,
            PCWSTR(instance.as_ptr()),
            CM_LOCATE_DEVNODE_NORMAL,
        )
    };
    (result == CR_SUCCESS).then_some(node)
}

fn usb_product_name(instance: &str) -> Option<String> {
    let node = locate_usb_node(instance)?;
    let mut text = [0u16; 128];
    let mut size = std::mem::size_of_val(&text) as u32;
    let mut kind = DEVPROPTYPE::default();
    let result = unsafe {
        CM_Get_DevNode_PropertyW(
            node,
            &DEVPKEY_Device_BusReportedDeviceDesc,
            &mut kind,
            Some(text.as_mut_ptr().cast()),
            &mut size,
            0,
        )
    };
    if result != CR_SUCCESS || kind != DEVPROP_TYPE_STRING {
        return None;
    }
    let text = text.get(..size as usize / 2)?;
    let end = text.iter().position(|&ch| ch == 0)?;
    String::from_utf16(&text[..end]).ok()
}

fn last_arrival(id: &str) -> Option<u64> {
    let node = locate_usb_node(id.strip_prefix("usb:")?)?;
    let mut kind = DEVPROPTYPE::default();
    let mut value = 0u64;
    let value_size = std::mem::size_of::<u64>() as u32;
    let mut size = value_size;
    let result = unsafe {
        CM_Get_DevNode_PropertyW(
            node,
            &DEVPKEY_Device_LastArrivalDate,
            &mut kind,
            Some((&mut value as *mut u64).cast()),
            &mut size,
            0,
        )
    };
    (result == CR_SUCCESS && kind == DEVPROP_TYPE_FILETIME && size == value_size && value != 0)
        .then_some(value)
}

fn changed_arrivals<'a>(
    ids: impl Iterator<Item = &'a str>,
    known: &mut BTreeMap<String, u64>,
    read: impl Fn(&str) -> Option<u64>,
) -> Vec<String> {
    let previous = std::mem::take(known);
    let mut changed = Vec::new();
    for id in ids {
        let before = previous.get(id).copied();
        // 属性暂时不可读时保留上次的到达时间，等下一次成功查询再比较。
        let Some(current) = read(id).or(before) else {
            continue;
        };
        if before.is_some_and(|value| value != current) {
            changed.push(id.to_owned());
        }
        known.insert(id.to_owned(), current);
    }
    changed
}

struct Notification {
    handle: HCMNOTIFICATION,
    sender: *mut SyncSender<()>,
}

impl Notification {
    fn register(sender: SyncSender<()>) -> Option<Self> {
        let mut filter = CM_NOTIFY_FILTER {
            cbSize: std::mem::size_of::<CM_NOTIFY_FILTER>() as u32,
            FilterType: CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE,
            ..Default::default()
        };
        filter.u.DeviceInterface = CM_NOTIFY_FILTER_0_2 {
            ClassGuid: GUID_DEVINTERFACE_USB_DEVICE,
        };
        let mut handle = HCMNOTIFICATION::default();
        let sender = Box::into_raw(Box::new(sender));
        let result = unsafe {
            CM_Register_Notification(
                &filter,
                Some(sender.cast()),
                Some(on_usb_change),
                &mut handle,
            )
        };
        if result == CR_SUCCESS {
            return Some(Self { handle, sender });
        }
        unsafe {
            drop(Box::from_raw(sender));
        }
        None
    }
}

impl Drop for Notification {
    fn drop(&mut self) {
        // 注销成功会等回调结束。失败时保留回调上下文，避免系统仍访问已释放的发送端。
        unsafe {
            if CM_Unregister_Notification(self.handle) == CR_SUCCESS {
                drop(Box::from_raw(self.sender));
            }
        }
    }
}

unsafe extern "system" fn on_usb_change(
    _: HCMNOTIFICATION,
    context: *const c_void,
    action: CM_NOTIFY_ACTION,
    _: *const CM_NOTIFY_EVENT_DATA,
    _: u32,
) -> u32 {
    if matches!(
        action,
        CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL | CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL
    ) {
        // 发送端在注销成功后释放。回调只唤醒工作线程，把 PnP 查询留给工作线程。
        let sender = unsafe { &*context.cast::<SyncSender<()>>() };
        let _ = sender.try_send(());
    }
    0
}

pub(super) fn run(
    tx: SyncSender<Vec<Device>>,
    stop: Arc<AtomicBool>,
    store: Store,
    wake: impl Fn(),
) {
    let _apartment = super::windows::Apartment::new();
    let (events, changes) = mpsc::sync_channel(1);
    let notification = Notification::register(events.clone());
    // 接口事件可能先于设备树更新。轻量的 USB 枚举为先到的通知和注册失败兜底。
    let scan_interval = Duration::from_secs(if notification.is_some() { 2 } else { 1 });
    run_scans(
        tx,
        stop,
        store,
        wake,
        changes,
        scan_interval,
        present_usb_instances,
        last_arrival,
    );
}

#[derive(Default)]
struct Enhancement {
    executable: Option<PathBuf>,
    worker: Option<halo_worker::Worker>,
    retiring: Option<(std::thread::JoinHandle<()>, Vec<halo_worker::Receiver>)>,
    targets: Vec<halo_worker::Receiver>,
    generation: u64,
    started: Option<Instant>,
    retry_after: Option<Instant>,
}

impl Enhancement {
    fn sync(
        &mut self,
        executable: Option<PathBuf>,
        targets: Vec<halo_worker::Receiver>,
        reconnected: bool,
        reassigned_to_native: bool,
        now: Instant,
    ) {
        let replaced = self.executable != executable;
        if replaced || targets.is_empty() || reassigned_to_native {
            if let Some(thread) = self.worker.take().and_then(halo_worker::Worker::shutdown) {
                self.retiring = Some((thread, self.targets.clone()));
            }
            self.retry_after = None;
        }
        self.executable = executable;
        if replaced || reconnected || self.targets != targets {
            self.targets = targets;
            self.generation = self.generation.wrapping_add(1);
            self.started = Some(now);
            if let Some(worker) = &self.worker {
                worker.set_targets(self.generation, self.targets.clone());
            }
        }
    }

    fn blocks_native(&self, id: &str) -> bool {
        self.retiring.as_ref().is_some_and(|(thread, targets)| {
            !thread.is_finished()
                && id.strip_prefix("usb:").is_some_and(|instance| {
                    targets.iter().any(|target| target.usb_instance == instance)
                })
        })
    }

    fn snapshot(&mut self, now: Instant) -> Option<Arc<halo_worker::Snapshot>> {
        if let Some((thread, _)) = &self.retiring {
            if !thread.is_finished() {
                return None;
            }
            self.retiring = None;
        }
        if self.targets.is_empty() {
            return None;
        }
        if self.worker.is_none() && self.retry_after.is_none_or(|at| now >= at) {
            let path = self.executable.as_ref()?.clone();
            self.worker = halo_worker::Worker::spawn(path).ok();
            self.retry_after = Some(now + Duration::from_secs(15));
            if let Some(worker) = &self.worker {
                worker.set_targets(self.generation, self.targets.clone());
            }
        }
        self.worker
            .as_ref()?
            .snapshot(now)
            .filter(|snapshot| snapshot.generation == self.generation)
    }
}

fn worker_receiver(id: &str) -> Option<halo_worker::Receiver> {
    let usb_instance = id.strip_prefix("usb:")?;
    let (hardware, _) = usb_instance.strip_prefix("USB\\")?.split_once('\\')?;
    let (vid, pid) = hardware.strip_prefix("VID_")?.split_once("&PID_")?;
    Some(halo_worker::Receiver {
        usb_instance: usb_instance.into(),
        vid: u16::from_str_radix(vid, 16).ok()?,
        pid: u16::from_str_radix(pid, 16).ok()?,
    })
}

fn enhancement_receiver(device: &Device) -> Option<halo_worker::Receiver> {
    if super::xbox::adapter(&device.id) {
        return None;
    }
    let target = worker_receiver(&device.id)?;
    // 05AC:024F 只开放已核对过 HID 接口与只读命令的接收器。
    ((target.vid, target.pid) != (0x05AC, 0x024F)
        || matches!(
            device.name.as_str(),
            GANSS_GS3104T_PRO_RECEIVER | GANSS_ES101T_RECEIVER | SONIX_024F_RECEIVER
        ))
    .then_some(target)
}

fn enhanced_icon_kind(kind: &str) -> Option<DeviceKind> {
    match kind {
        "mouse" => Some(DeviceKind::Mouse),
        "keyboard" => Some(DeviceKind::Keyboard),
        "headset" => Some(DeviceKind::Headphones),
        "gamepad" => Some(DeviceKind::Gamepad),
        "microphone" => Some(DeviceKind::Mic),
        _ => None,
    }
}

fn merge_enhanced(
    devices: &[Device],
    snapshot: &halo_worker::Snapshot,
    started: Instant,
    now: Instant,
) -> Option<Vec<Device>> {
    let mut grouped: BTreeMap<&str, BTreeMap<&str, &halo_worker::Reading>> = BTreeMap::new();
    for observed in &snapshot.devices {
        let Some(instance) = observed.usb_instance.as_deref() else {
            continue;
        };
        if observed.online == Some(false)
            || !observed.sampled_at.is_some_and(|at| {
                at >= started && now.saturating_duration_since(at) <= super::FRESH_FOR
            })
        {
            continue;
        }
        grouped
            .entry(instance)
            .or_default()
            .insert(&observed.key, observed);
    }
    if grouped.is_empty() {
        return None;
    }
    let mut merged = Vec::with_capacity(devices.len());
    for receiver in devices {
        let records = receiver
            .id
            .strip_prefix("usb:")
            .and_then(|id| grouped.get(id));
        let Some(records) = records.filter(|_| receiver.reading.is_none()) else {
            merged.push(receiver.clone());
            continue;
        };
        for observed in records.values() {
            let mut device = receiver.clone();
            // 同一接收器的其他设备暂时离线时，仍按设备自己的标识跟踪电量。
            device.id.push('#');
            device.id.push_str(&observed.key);
            device.name.clone_from(&observed.name);
            device.receiver_icon_kind = enhanced_icon_kind(&observed.kind)
                .or_else(|| named_device_kind(&observed.name))
                .or(receiver.receiver_icon_kind);
            device.battery = observed.level;
            device.reading = observed
                .level
                .zip(observed.sampled_at)
                .map(|(percent, sampled)| {
                    let mut reading = BatteryReading::new(
                        percent,
                        BatterySource::UsbReceiver,
                        sampled,
                        observed.charging,
                    );
                    reading.approximate = observed.approximate;
                    reading
                });
            if device.reading.is_none() {
                device.charging_only = observed.charging.zip(observed.sampled_at);
            }
            merged.push(device);
        }
    }
    Some(merged)
}

fn run_scans(
    tx: SyncSender<Vec<Device>>,
    stop: Arc<AtomicBool>,
    store: Store,
    wake: impl Fn(),
    changes: mpsc::Receiver<()>,
    scan_interval: Duration,
    scan: impl Fn() -> Option<Vec<String>>,
    read_arrival: impl Fn(&str) -> Option<u64>,
) {
    let mut active = store.package();
    let mut next_scan = Instant::now();
    let mut instances = None;
    let mut latest: Option<Vec<Device>> = None;
    let mut published = None;
    let mut battery = usb_battery::Poller::new();
    let mut enhancement = Enhancement::default();
    let mut arrivals = BTreeMap::new();
    while !stop.load(Ordering::Relaxed) {
        let selected = store.package();
        let enhanced_executable = selected
            .as_ref()
            .and_then(|_| store.component()?.executable());
        let now = Instant::now();
        let changed = match (&selected, &active) {
            (Some(selected), Some(active)) => !Arc::ptr_eq(selected, active),
            _ => selected.is_some() != active.is_some(),
        };
        if now >= next_scan || changed || enhancement.executable != enhanced_executable {
            active = selected;
            let found = scan();
            let scanned = found.is_some();
            if let Some(found) = found {
                instances = Some(found);
            }
            // 启停和更新按最新识别表重算，刚好枚举失败时也能移除已停用的扩展项。
            latest = instances
                .as_ref()
                .map(|ids| {
                    let mut devices = receiver_snapshot(active.as_deref(), ids);
                    super::xbox::replace_adapters(&mut devices);
                    devices
                });
            if let Some(devices) = &latest {
                battery.sync(devices, active.as_deref(), now, enhanced_executable.is_some());
                let changed_ids = if scanned {
                    // 两次扫描之间重插时，实例 ID 可能相同，Windows 的到达时间会变化。
                    if enhanced_executable.is_some() {
                        changed_arrivals(
                            devices.iter().map(|device| device.id.as_str()),
                            &mut arrivals,
                            &read_arrival,
                        )
                    } else {
                        changed_arrivals(battery.target_ids(), &mut arrivals, &read_arrival)
                    }
                } else {
                    Vec::new()
                };
                for id in &changed_ids {
                    battery.invalidate(id);
                }
                let (targets, reassigned) = if enhanced_executable.is_some() {
                    let native: BTreeSet<_> = battery
                        .target_ids()
                        .filter_map(|id| id.strip_prefix("usb:"))
                        .collect();
                    let devices = devices
                        .iter()
                        .filter(|device| !usb_battery::is_reading(&device.id))
                        .filter_map(enhancement_receiver)
                        .filter(|target| !native.contains(target.usb_instance.as_str()))
                        .collect();
                    let reassigned = enhancement
                        .targets
                        .iter()
                        .any(|target| native.contains(target.usb_instance.as_str()));
                    (devices, reassigned)
                } else {
                    (Vec::new(), false)
                };
                enhancement.sync(
                    enhanced_executable,
                    targets,
                    !changed_ids.is_empty(),
                    reassigned,
                    now,
                );
            }
            next_scan = now + scan_interval;
        }
        if let Some(devices) = &mut latest {
            battery.poll(devices, now, |id| enhancement.blocks_native(id));
            let enhanced = enhancement
                .snapshot(now)
                .and_then(|snapshot| merge_enhanced(devices, &snapshot, enhancement.started?, now));
            let devices = enhanced.as_ref().unwrap_or(devices);
            if published.as_ref() != Some(devices) {
                match tx.try_send(devices.clone()) {
                    Ok(()) => {
                        published = Some(devices.clone());
                        wake();
                    }
                    Err(TrySendError::Full(_)) => {}
                    Err(TrySendError::Disconnected(_)) => break,
                }
            }
        }
        if changes.recv_timeout(Duration::from_millis(200)).is_ok() {
            next_scan = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bt::compat::builtin_data;
    use serde_json::json;

    fn receiver_snapshot_with_product(
        pack: Option<&Package>,
        instances: impl IntoIterator<Item = impl AsRef<str>>,
        product_name: impl Fn(&str) -> Option<String>,
    ) -> Vec<Device> {
        receiver_snapshot_with_metadata(pack, instances, product_name, |_| None)
    }

    #[test]
    fn known_receiver_icons_do_not_require_battery() {
        let package = Package::parse(r#"{
            "id":"daozai.wireless-receivers","api_version":1,"version":"1",
            "receivers":[
                {"vid":"1532","pid":"00E6","name":"雷蛇 Viper V4 Pro 2.4G 接收器"},
                {"vid":"1532","pid":"057D","name":"雷蛇 BlackShark V3 X HyperSpeed 2.4G 接收器"}
            ]
        }"#.as_bytes()).unwrap();
        let devices = receiver_snapshot_with_product(
            Some(&package),
            [
                r"USB\VID_1532&PID_00E6\MOUSE",
                r"USB\VID_1532&PID_057D\HEADSET",
                r"USB\VID_41E4&PID_2001\KEYBOARD",
                r"USB\VID_046D&PID_C548\SHARED",
            ],
            |_| None,
        );
        assert_eq!(
            devices.iter().map(Device::icon_kind).collect::<Vec<_>>(),
            [DeviceKind::Receiver24G, DeviceKind::Mouse, DeviceKind::Headphones, DeviceKind::Keyboard]
        );
        assert!(devices.iter().all(|device| device.battery.is_none()));
    }

    #[test]
    fn receiver_type_uses_host_metadata_and_keeps_shared_receivers_generic() {
        const SHARED: &str = r"USB\VID_046D&PID_C548\SHARED";
        const HID: &str = r"USB\VID_24AE&PID_1466\HID";
        const PRODUCT: &str = r"USB\VID_391D&PID_1A01\PRODUCT";
        let devices = receiver_snapshot_with_metadata(
            None,
            [SHARED, HID, PRODUCT],
            |instance| (instance == PRODUCT).then(|| "Wireless Mouse".into()),
            |_| Some(DeviceKind::Gamepad),
        );
        assert_eq!(
            devices.iter().map(Device::icon_kind).collect::<Vec<_>>(),
            [DeviceKind::Receiver24G, DeviceKind::Gamepad, DeviceKind::Mouse]
        );
    }

    #[test]
    fn receiver_enhancement_joins_only_current_physical_receivers() {
        const FIRST: &str = r"USB\VID_0B05&PID_1ACE\FIRST";
        const SECOND: &str = r"USB\VID_0B05&PID_1ACE\SECOND";
        let first = Device {
            id: format!("usb:{FIRST}"),
            name: "ROG OMNI 接收器".into(),
            kind: DeviceKind::Receiver24G,
            ..Default::default()
        };
        let mut second = first.clone();
        second.id = format!("usb:{SECOND}");
        let now = Instant::now();
        let started = now - Duration::from_secs(5);
        let make_reading = |instance: &str, key: &str, kind: &str, level: Option<u8>, time: Instant| {
            let mut reading: halo_worker::Reading = serde_json::from_value(json!({
                "key": key, "name": key, "kind": kind,
                "level": level, "charging": true, "online": true,
                "vid": 0x0B05, "pid": 0x1ACE, "usb_instance": instance,
                "fresh": true, "age_ms": 0
            }))
            .unwrap();
            reading.sampled_at = Some(time);
            reading
        };
        let mut snapshot = halo_worker::Snapshot {
            generation: 2,
            observed: now,
            devices: vec![
                make_reading(FIRST, "A", "mouse", Some(0), now),
                make_reading(FIRST, "B", "headset", None, now),
                make_reading(SECOND, "C", "keyboard", Some(100), started - Duration::from_millis(1)),
            ],
        };
        assert_eq!(worker_receiver(&first.id).unwrap().usb_instance, FIRST);
        let merged =
            merge_enhanced(&[first.clone(), second.clone()], &snapshot, started, now).unwrap();
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].id, format!("{}#A", first.id));
        assert_eq!(merged[0].battery, Some(0));
        assert_eq!(merged[0].kind, DeviceKind::Receiver24G);
        assert_eq!(merged[0].icon_kind(), DeviceKind::Mouse);
        assert_eq!(merged[1].icon_kind(), DeviceKind::Headphones);
        assert_eq!(merged[2].icon_kind(), DeviceKind::Receiver24G);
        assert_eq!(merged[1].battery, None);
        assert_eq!(merged[1].charging_only, Some((true, now)));
        assert_eq!(merged[2], second);

        let mut identified = first.clone();
        identified.receiver_icon_kind = Some(DeviceKind::Mouse);
        snapshot.devices[0].kind.clear();
        let without_reported_kind = merge_enhanced(&[identified], &snapshot, started, now).unwrap();
        assert_eq!(without_reported_kind[0].icon_kind(), DeviceKind::Mouse);
        assert_eq!(without_reported_kind[1].icon_kind(), DeviceKind::Headphones);
        snapshot.devices[0].kind = "mouse".into();

        snapshot.devices[1].online = Some(false);
        let only_first =
            merge_enhanced(std::slice::from_ref(&first), &snapshot, started, now).unwrap();
        assert_eq!(only_first, merged[..1]);

        snapshot.devices[0].sampled_at = Some(started - Duration::from_millis(1));
        snapshot.devices[1].online = Some(true);
        let only_second = merge_enhanced(&[first], &snapshot, started, now).unwrap();
        assert_eq!(only_second, merged[1..2]);
    }

    #[test]
    fn verified_receiver_name_is_shown_without_battery_or_charging() {
        const INSTANCE: &str = r"USB\VID_05AC&PID_024F\ZH980-RADIO";
        let devices = receiver_snapshot_with_product(None, [INSTANCE], |_| Some("2.4G Dongle".into()));
        let now = Instant::now();
        let mut reading: halo_worker::Reading = serde_json::from_value(json!({
            "key": "zh980", "name": "佐赫 ZH980", "kind": "keyboard",
            "level": null, "charging": null, "online": true,
            "vid": 0x05AC, "pid": 0x024F, "usb_instance": INSTANCE,
            "fresh": true, "age_ms": 0
        }))
        .unwrap();
        reading.sampled_at = Some(now);
        let snapshot = halo_worker::Snapshot {
            generation: 1,
            observed: now,
            devices: vec![reading],
        };
        let merged = merge_enhanced(&devices, &snapshot, now, now).unwrap();
        assert_eq!(merged[0].name, "佐赫 ZH980");
        assert_eq!(merged[0].icon_kind(), DeviceKind::Keyboard);
        assert_eq!(merged[0].battery, None);
        assert_eq!(merged[0].charging_only, None);
    }

    #[test]
    fn enhanced_icon_maps_only_known_device_types() {
        for (kind, expected) in [
            ("mouse", Some(DeviceKind::Mouse)),
            ("keyboard", Some(DeviceKind::Keyboard)),
            ("headset", Some(DeviceKind::Headphones)),
            ("gamepad", Some(DeviceKind::Gamepad)),
            ("microphone", Some(DeviceKind::Mic)),
            ("", None),
            ("unknown", None),
        ] {
            assert_eq!(enhanced_icon_kind(kind), expected, "{kind}");
        }
    }

    #[test]
    fn receiver_arrival_change_detects_replug_without_missing_snapshot() {
        let first = r"usb:USB\VID_3554&PID_F58A\A";
        let second = r"usb:USB\VID_3554&PID_F58A\B";
        let ids = [first, second];
        let mut known = BTreeMap::new();

        assert!(changed_arrivals(ids.into_iter(), &mut known, |_| Some(10)).is_empty());
        assert!(
            changed_arrivals(ids.into_iter(), &mut known, |id| (id == second)
                .then_some(10))
            .is_empty()
        );
        assert_eq!(known[first], 10);
        assert_eq!(
            changed_arrivals(ids.into_iter(), &mut known, |id| Some(if id == first {
                11
            } else {
                10
            })),
            [first]
        );
        assert_eq!(known[first], 11);

        assert!(changed_arrivals([second].into_iter(), &mut known, |_| Some(10)).is_empty());
        assert!(!known.contains_key(first));
    }

    #[test]
    fn receiver_snapshot_native_catalog_covers_all_without_plugin() {
        let rows = builtin_data();
        let instances: Vec<_> = rows
            .iter()
            .map(|row| {
                format!(
                    r"USB\VID_{}&PID_{}\DEVICE",
                    row["vid"].as_str().unwrap(),
                    row["pid"].as_str().unwrap()
                )
            })
            .collect();
        let devices = receiver_snapshot(None, &instances);
        assert_eq!(devices.len(), rows.len());
        for (instance, row) in instances.iter().zip(rows) {
            let device = devices
                .iter()
                .find(|device| device.id == format!("usb:{instance}"))
                .unwrap();
            assert_eq!(Some(device.name.as_str()), row["name"].as_str());
        }
    }

    #[test]
    fn receiver_worker_tracks_compat_pack_lifecycle() {
        let store = Store::default();
        let scans = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            let (tx, rx) = mpsc::sync_channel(1);
            let (_events, changes) = mpsc::sync_channel(1);
            let stop = Arc::new(AtomicBool::new(false));
            let worker_stop = stop.clone();
            let service = crate::bt::Service { rx, stop, airpods_active: None };
            let worker_store = store.clone();
            let scans = &scans;
            scope.spawn(move || {
                run_scans(
                    tx,
                    worker_stop,
                    worker_store,
                    || {},
                    changes,
                    Duration::from_secs(60),
                    || {
                        let count = scans.fetch_add(1, Ordering::Relaxed);
                        // 首次枚举成功。之后模拟 PnP 读取失败，验证启停仍能重新匹配实体列表。
                        (count == 0).then(|| {
                            [
                                r"USB\VID_2717&PID_5055\DEVICE_2",
                                r"USB\VID_046D&PID_C542\DEVICE_1",
                                r"usb\vid_046d&pid_c542\device_1",
                                r"USB\VID_046D&PID_C542&MI_00\INTERFACE_1",
                            ]
                            .map(str::to_owned)
                            .to_vec()
                        })
                    },
                    |_| None,
                );
            });

            let snapshot = || service.rx.recv_timeout(Duration::from_secs(3)).unwrap();
            let baseline = snapshot();
            assert_eq!(baseline.len(), 1);
            assert_eq!(baseline[0].name, "小米无线键鼠套装 2");
            let mut data = json!({
                "id":"daozai.wireless-receivers","api_version":1,"version":"1.1.0",
                "receivers":[
                    {"vid":"2717","pid":"5055","name":"兼容包里的同型号名称"},
                    {"vid":"046D","pid":"C542","name":"罗技 Nano 接收器"}
                ]
            });
            let parse = |data: &serde_json::Value| {
                Package::parse(&serde_json::to_vec(data).unwrap()).unwrap()
            };
            store.set(Some(parse(&data)));

            let updated = snapshot();
            assert_eq!(updated.len(), 2);
            assert_eq!(updated[0].name, "罗技 Nano 接收器");
            assert_eq!(updated[0].id, r"usb:USB\VID_046D&PID_C542\DEVICE_1");
            assert_eq!(updated[1], baseline[0]);
            assert_eq!(store.package().unwrap().version(), "1.1.0");

            data["version"] = json!("1.2.0");
            data["receivers"][1]["name"] = json!("罗技 Nano 无线接收器");
            store.set(Some(parse(&data)));
            let latest = snapshot();
            assert_eq!(latest[0].name, "罗技 Nano 无线接收器");
            assert_eq!(latest[1], baseline[0]);

            store.set(None);
            assert_eq!(snapshot(), baseline);
            store.set(Some(parse(&data)));
            assert_eq!(snapshot(), latest);
            store.set(None);
            assert_eq!(snapshot(), baseline);
            assert!(store.package().is_none());
        });
    }

    #[test]
    #[ignore = "需本机插有小米无线键鼠套装 2 的接收器"]
    fn receiver_live_usb_builtin_survives_plugin_lifecycle() {
        let store = Store::default();
        let assert_xiaomi = || {
            let devices =
                receiver_snapshot(store.package().as_deref(), present_usb_instances().unwrap());
            let xiaomi: Vec<_> = devices
                .iter()
                .filter(|device| device.id.starts_with(r"usb:USB\VID_2717&PID_5055\"))
                .collect();
            assert_eq!(xiaomi.len(), 1, "请插入一枚小米无线键鼠套装 2 的接收器");
            assert_eq!(xiaomi[0].name, "小米无线键鼠套装 2");
            assert_eq!(xiaomi[0].battery, None);
        };
        assert_xiaomi();
        let data = json!({
            "id":"daozai.wireless-receivers","api_version":1,"version":"1.0.1",
            "receivers":[{"vid":"2717","pid":"5055","name":"兼容包里的同型号名称"}]
        });
        let package = Package::parse(&serde_json::to_vec(&data).unwrap()).unwrap();
        store.set(Some(package));
        assert_xiaomi();
        store.set(None);
        assert_xiaomi();
    }

    #[test]
    fn receiver_snapshot_uses_physical_usb_instance() {
        let devices = receiver_snapshot(
            None,
            [
                r"USB\VID_2717&PID_5055\5&AAA&0&1",
                r"usb\vid_2717&pid_5055\5&aaa&0&1",
                r"USB\VID_2717&PID_5055&MI_00\6&BBB&0&0000",
                r"USB\VID_2717&PID_5055&MI_01\6&BBB&0&0001",
                r"HID\VID_2717&PID_5055&MI_01\7&CCC&0&0000",
                r"USB\VID_2717&PID_5055\5&AAA&0&2",
            ],
        );
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].id, r"usb:USB\VID_2717&PID_5055\5&AAA&0&1");
        assert_eq!(devices[1].id, r"usb:USB\VID_2717&PID_5055\5&AAA&0&2");
        assert!(devices
            .iter()
            .all(|device| device.kind == DeviceKind::Receiver24G
                && device.connected
                && device.battery.is_none()
                && device.reading.is_none()));
    }

    #[test]
    fn apple_shared_id_recognizes_only_confirmed_wireless_product_names() {
        let devices = receiver_snapshot_with_product(
            None,
            [
                r"USB\VID_05AC&PID_024F\GANSS",
                r"USB\VID_05AC&PID_024F\K99",
                r"USB\VID_05AC&PID_024F\APPLE",
                r"USB\VID_05AC&PID_024F\UNKNOWN",
                r"USB\VID_05AC&PID_024F\ZH980-RADIO",
                r"USB\VID_05AC&PID_024F\ZH980-WIRED",
                r"USB\VID_05AC&PID_024F&MI_00\KEYBOARD",
            ],
            |instance| match instance.rsplit('\\').next().unwrap() {
                "GANSS" => Some(" GS3104T-PRO 2.4g ".into()),
                "K99" => Some("2.4G Wireless Receiver".into()),
                "APPLE" => Some("Apple Keyboard".into()),
                "UNKNOWN" => None,
                "ZH980-RADIO" => Some("2.4G Dongle".into()),
                "ZH980-WIRED" => Some("ZH980".into()),
                _ => panic!("子接口不应查询产品名"),
            },
        );
        assert_eq!(devices.len(), 3);
        assert_eq!(devices[0].name, "GANSS GS3104T Pro 2.4G 接收器");
        assert_eq!(devices[1].name, "2.4G 键盘接收器");
        assert!(enhancement_receiver(&devices[0]).is_some());
        assert!(enhancement_receiver(&devices[1]).is_none());
        assert_eq!(devices[2].name, SONIX_024F_RECEIVER);
        assert!(enhancement_receiver(&devices[2]).is_some());
    }

    #[test]
    fn release_feedback_recognizes_confirmed_new_receivers() {
        let devices = receiver_snapshot_with_product(
            None,
            [
                r"USB\VID_05AC&PID_024F\ES101T",
                r"USB\VID_05AC&PID_024F\APPLE",
                r"USB\VID_374A&PID_A329\VKM5",
                r"USB\VID_248D&PID_5B5F\SC580SE",
                r"USB\VID_3537&PID_1098\GAMESIR",
                r"USB\VID_3537&PID_2106\ASLEEP",
                r"USB\VID_045E&PID_028E\XINPUT",
                r"USB\VID_3837&PID_6008\V9-DOCK",
                r"USB\VID_3837&PID_600A\V9-AUDIO",
                r"USB\VID_388D&PID_0001\FLOW2",
            ],
            |instance| instance.ends_with("ES101T").then(|| " ES101T 2.4g ".into()),
        );
        assert_eq!(devices.len(), 6);
        let ganss = devices.iter().find(|device| device.id.ends_with("ES101T")).unwrap();
        assert!(enhancement_receiver(ganss).is_some());
        assert!(devices.iter().any(|device| device.name.contains("VK M5 PRO")));
        assert!(devices.iter().any(|device| device.name.contains("Flow 2")));
        assert!(devices.iter().all(|device| !device.id.ends_with("V9-DOCK")));
    }

    #[test]
    fn mchose_1018_labels_each_receiver_before_battery_is_available() {
        let manifest = json!({
            "id": "daozai.wireless-receivers", "api_version": 1, "version": "1.5.5",
            "receivers": [{"vid": "3837", "pid": "1018", "name": "迈从 2.4G 鼠标接收器"}]
        });
        let package = Package::parse(&serde_json::to_vec(&manifest).unwrap()).unwrap();
        let first = r"USB\VID_3837&PID_1018\FIRST";
        let second = r"USB\VID_3837&PID_1018\SECOND";
        for ([first_product, second_product], expected) in [
            ([Some("MCHOSE A7 V3 Ultra+"), Some(" MCHOSE K5 Ultra ")],
             ["迈从 A7 V3 Ultra+ 2.4G 接收器", "迈从 K5 Ultra 2.4G 接收器"]),
            ([Some("MCHOSE A7 V3 Pro"), Some("MCHOSE K7 V2 Ultra+")],
             ["迈从 A7 V3 Pro 2.4G 接收器", "迈从 K7 V2 Ultra+ 2.4G 接收器"]),
            ([Some("MCHOSE K5 Ultra Max"), None],
             ["迈从 2.4G 接收器", "迈从 2.4G 接收器"]),
        ] {
            let devices = receiver_snapshot_with_product(Some(&package), [second, first], |instance| {
                (if instance == first { first_product } else { second_product }).map(str::to_owned)
            });
            assert_eq!(devices.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(), expected);
            assert!(devices.iter().all(|device| device.battery.is_none() && device.reading.is_none()));
        }
    }

    #[test]
    fn x87_v2_shared_ids_require_specific_product_names_for_static_labels() {
        let devices = receiver_snapshot_with_product(
            None,
            [
                r"USB\VID_0C45&PID_FEF9\GENERIC",
                r"USB\VID_0C45&PID_FEF9\X87",
                r"USB\VID_0C45&PID_FEFA\X87",
                r"USB\VID_0C45&PID_FEFA\GENERIC",
                r"USB\VID_0C45&PID_80BB\WIRED",
            ],
            |instance| match instance {
                r"USB\VID_0C45&PID_FEF9\X87" => Some("X87 V2".into()),
                r"USB\VID_0C45&PID_FEFA\X87" => Some("EWEADN X87".into()),
                _ => Some("2.4G Dongle".into()),
            },
        );
        assert_eq!(
            devices.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
            [
                "Sonix 2.4G 键盘接收器",
                "前行者 X87 V2 2.4G 接收器",
                "Sonix 2.4G 键盘接收器",
                "前行者 X87 V2 (1K) 2.4G 接收器",
            ]
        );
    }

    #[test]
    fn receiver_snapshot_excludes_unverified_vid_pid_and_non_usb_nodes() {
        assert!(receiver_snapshot(
            None,
            [
                r"USB\VID_8087&PID_0026\5&AAA&0&1",
                r"USB\VID_046D&PID_C08B\5&AAA&0&2",
                r"USB\VID_046D&PID_C51B\5&AAA&0&3",
                r"USB\VID_046D&PID_C548\",
                r"USB\VID_046D&PID_C548\A\B",
                r"HID\VID_046D&PID_C548\A",
            ]
        )
        .is_empty());
        assert_eq!(
            receiver_snapshot(None, [r"USB\VID_046D&PID_C548\A"])[0].name,
            "罗技 Bolt 接收器"
        );
    }

    #[test]
    fn nut108_snapshot_accepts_only_the_wireless_product() {
        let devices = receiver_snapshot_with_product(
            None,
            [
                r"USB\VID_342D&PID_E554\WIRELESS",
                r"USB\VID_342D&PID_E554\WIRED",
                r"USB\VID_342D&PID_E554\UNKNOWN",
                r"USB\VID_342D&PID_E554&MI_00\WIRELESS",
            ],
            |instance| match instance.rsplit('\\').next().unwrap() {
                "WIRELESS" => Some(" NUT108 2.4G WIRELESS ".into()),
                "WIRED" => Some("NUT108".into()),
                "UNKNOWN" => None,
                _ => unreachable!(),
            },
        );
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].name, NUT108_RECEIVER);
        assert!(devices[0].id.ends_with(r"\WIRELESS"));
    }

    #[test]
    fn receiver_usb_change_notifications_wake_the_scanner() {
        let (sender, changes) = mpsc::sync_channel(1);
        let context = std::ptr::from_ref(&sender).cast();
        for action in [
            CM_NOTIFY_ACTION_DEVICEINTERFACEARRIVAL,
            CM_NOTIFY_ACTION_DEVICEINTERFACEREMOVAL,
        ] {
            for _ in 0..2 {
                assert_eq!(
                    unsafe {
                        on_usb_change(
                            HCMNOTIFICATION::default(),
                            context,
                            action,
                            std::ptr::null(),
                            0,
                        )
                    },
                    0
                );
            }
            assert_eq!(changes.try_recv(), Ok(()));
            assert_eq!(changes.try_recv(), Err(mpsc::TryRecvError::Empty));
        }
    }

    #[test]
    #[ignore = "按需验证本机 USB 通知及接收器枚举"]
    fn receiver_live_usb_sources() {
        let (sender, _changes) = mpsc::sync_channel(1);
        let _notification = Notification::register(sender).expect("Windows USB 拔插通知注册应成功");
        let devices = receiver_snapshot(
            None,
            present_usb_instances().expect("Windows 已插入 USB 设备枚举应成功"),
        );
        for device in devices {
            println!(
                "{} | id={} | 电量={:?}",
                device.name, device.id, device.battery
            );
        }
    }
}
