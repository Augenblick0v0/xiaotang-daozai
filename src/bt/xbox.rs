//! 通过 Windows 手柄 API 读取 Xbox 无线适配器上的手柄。
use super::{Device, DeviceKind, XboxBattery};
use windows::{
    Gaming::Input::RawGameController,
    Win32::UI::Input::XboxController::*,
};

pub(super) fn adapter(id: &str) -> bool {
    id.strip_prefix(r"usb:USB\")
        .and_then(|instance| instance.split_once('\\'))
        .is_some_and(|(hardware, _)| matches!(hardware, "VID_045E&PID_02E6" | "VID_045E&PID_02FE"))
}

fn wireless_xbox(vendor: u16, product: u16, wireless: bool) -> bool {
    // 微软 Xbox One / Series / Elite / Adaptive 的非蓝牙设备 ID。
    wireless && vendor == 0x045E
        && matches!(product, 0x02D1 | 0x02DD | 0x02E3 | 0x02EA | 0x02FF | 0x0B00 | 0x0B0A | 0x0B12)
}

fn capacity_level(remaining: i32, full: i32) -> Option<XboxBattery> {
    if full <= 0 || !(0..=full).contains(&remaining) {
        return None;
    }
    let segments = (remaining as u64 * 5).div_ceil(full as u64).max(1);
    Some(match segments {
        1 => XboxBattery::Critical,
        2 => XboxBattery::Low,
        3 => XboxBattery::Medium,
        4 => XboxBattery::High,
        _ => XboxBattery::Full,
    })
}

fn gamepad_level(controller: &RawGameController) -> Option<XboxBattery> {
    let report = controller.TryGetBatteryReport().ok()?;
    let remaining = report.RemainingCapacityInMilliwattHours().ok()?.Value().ok()?;
    let full = report.FullChargeCapacityInMilliwattHours().ok()?.Value().ok()?;
    capacity_level(remaining, full)
}

fn xinput_level(info: XINPUT_BATTERY_INFORMATION) -> Option<XboxBattery> {
    if !matches!(info.BatteryType, BATTERY_TYPE_ALKALINE | BATTERY_TYPE_NIMH) {
        return None;
    }
    match info.BatteryLevel {
        BATTERY_LEVEL_EMPTY => Some(XboxBattery::Critical),
        BATTERY_LEVEL_LOW => Some(XboxBattery::Low),
        BATTERY_LEVEL_MEDIUM => Some(XboxBattery::Medium),
        BATTERY_LEVEL_FULL => Some(XboxBattery::Full),
        _ => None,
    }
}

fn single_xinput_level() -> Option<XboxBattery> {
    // XInput 的槽位没有可匹配的设备标识。只有单一活动手柄时才使用它的读数。
    let mut attached = (0..XUSER_MAX_COUNT).filter(|&slot| {
        let mut cap = XINPUT_CAPABILITIES::default();
        unsafe { XInputGetCapabilities(slot, XINPUT_FLAG_GAMEPAD, &mut cap) == 0 }
    });
    let slot = attached.next()?;
    if attached.next().is_some() {
        return None;
    }
    let mut info = XINPUT_BATTERY_INFORMATION::default();
    if unsafe { XInputGetBatteryInformation(slot, BATTERY_DEVTYPE_GAMEPAD, &mut info) } != 0 {
        return None;
    }
    xinput_level(info)
}

pub(super) fn replace_adapters(devices: &mut Vec<Device>) {
    if !devices.iter().any(|device| adapter(&device.id)) {
        return;
    }
    let Ok(controllers) = RawGameController::RawGameControllers() else { return };
    let mut gamepads: Vec<_> = controllers.into_iter().filter_map(|controller| {
        if !wireless_xbox(
            controller.HardwareVendorId().ok()?,
            controller.HardwareProductId().ok()?,
            controller.IsWireless().ok()?,
        ) {
            return None;
        }
        let id = controller.NonRoamableId().ok()?;
        if id.is_empty() {
            return None;
        }
        let battery = gamepad_level(&controller).unwrap_or(XboxBattery::Unknown);
        Some(Device {
            id: format!("xbox:{id}"),
            name: crate::tr!("Xbox 无线手柄", "Xbox Wireless Controller").into(),
            kind: DeviceKind::Gamepad,
            xbox_battery: Some(battery),
            ..Default::default()
        })
    }).collect();
    if gamepads.is_empty() {
        return;
    }
    if let [gamepad] = gamepads.as_mut_slice() {
        if gamepad.xbox_battery == Some(XboxBattery::Unknown) {
            gamepad.xbox_battery = Some(single_xinput_level().unwrap_or(XboxBattery::Unknown));
        }
    }
    gamepads.sort_unstable_by(|left, right| left.id.cmp(&right.id));
    gamepads.dedup_by(|left, right| left.id == right.id);
    devices.retain(|device| !adapter(&device.id));
    devices.extend(gamepads);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xbox_maps_capacity_to_five_segments() {
        use XboxBattery::*;
        for (remaining, expected) in [
            (0, Critical), (20, Critical), (21, Low), (40, Low), (41, Medium),
            (60, Medium), (61, High), (80, High), (81, Full), (100, Full),
        ] {
            assert_eq!(capacity_level(remaining, 100), Some(expected));
            assert_eq!(expected.segments(), (remaining as u32).div_ceil(20).max(1) as u8);
        }
        assert_eq!(capacity_level(50, 0), None);
        assert_eq!(capacity_level(-1, 100), None);
        assert_eq!(capacity_level(101, 100), None);
    }

    #[test]
    fn xbox_decodes_xinput_grades_without_wired_or_unknown_values() {
        for (level, expected) in [
            (BATTERY_LEVEL_EMPTY, XboxBattery::Critical),
            (BATTERY_LEVEL_LOW, XboxBattery::Low),
            (BATTERY_LEVEL_MEDIUM, XboxBattery::Medium),
            (BATTERY_LEVEL_FULL, XboxBattery::Full),
        ] {
            assert_eq!(xinput_level(XINPUT_BATTERY_INFORMATION {
                BatteryType: BATTERY_TYPE_ALKALINE, BatteryLevel: level,
            }), Some(expected));
            for battery_type in [BATTERY_TYPE_DISCONNECTED, BATTERY_TYPE_WIRED, BATTERY_TYPE_UNKNOWN] {
                assert_eq!(xinput_level(XINPUT_BATTERY_INFORMATION {
                    BatteryType: battery_type, BatteryLevel: level,
                }), None);
            }
        }
    }

    #[test]
    fn xbox_matches_wireless_microsoft_gamepads_and_official_adapters() {
        assert!(adapter(r"usb:USB\VID_045E&PID_02FE\FIXTURE"));
        assert!(adapter(r"usb:USB\VID_045E&PID_02E6\FIXTURE"));
        assert!(!adapter(r"usb:USB\VID_045E&PID_02FE&MI_00\FIXTURE"));
        assert!(wireless_xbox(0x045E, 0x0B12, true));
        assert!(!wireless_xbox(0x045E, 0x0B12, false));
        assert!(!wireless_xbox(0x045E, 0x0B13, true));
        assert!(!wireless_xbox(0x045E, 0x028E, true));
        assert!(!wireless_xbox(0x1234, 0x0B12, true));
    }
}
