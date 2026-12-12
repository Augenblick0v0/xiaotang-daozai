//! CompX 2.4G 无线键盘接收器（3554:FA09，如前行者 GS98 / 狼蛛 F75 等）的只读电量查询。
//!
//! 20 字节 0x13 帧格式参考 aula-f75-hub（MIT），并由 Windows 11 实机抓包验证。
//! https://github.com/bakiakyol/aula-f75-hub/blob/main/docs/protocol.md
//!
//! 完整许可声明见 THIRD_PARTY_NOTICES.txt。

use super::super::usb_hid::{self, Handle};
use std::time::{Duration, Instant};
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

const REPORT_LEN: usize = 20;
const REPORT_ID: u8 = 0x13;
const CMD_IDENTITY: u8 = 0x05;
const CMD_ONLINE: u8 = 0x07;
const CMD_BATTERY: u8 = 0x4a;
const ONLINE_TIMEOUT: Duration = Duration::from_millis(400);
const BATTERY_TIMEOUT: Duration = Duration::from_millis(800);

pub(super) fn read(instance: &str) -> Option<(u8, Option<bool>)> {
    // 01BB 的实测样本仅确认直接读电量及校验和，保留充电状态未知。
    // https://github.com/wushuai0802/myfinder-device-battery/blob/main/engine/tests/test_vgn_beiying.py
    let shared_by = instance.starts_with(r"USB\VID_258A&PID_01BB\");
    // V98 Pro V3 的接收器仅使用 VGN HUB 的直接电量查询。
    // https://github.com/RIVERCROFT111/wdbattery
    let vgn_v98_pro_v3 = instance.starts_with(r"USB\VID_258A&PID_024F\");
    // Poller 传入 usb:USB\...。迈从 2001 只使用已实测的电量命令。
    let mchose = instance.strip_prefix("usb:").unwrap_or(instance).starts_with(r"USB\VID_41E4&PID_2001\");
    if any_keyboard_key_pressed() {
        return None;
    }
    let mut matches = usb_hid::collections(instance).into_iter().filter(|c| {
        (c.usage_page, c.usage) == (0xff02, 0x0002)
            && (!mchose || c.interface == Some(1))
            && c.input_len == REPORT_LEN
            && c.output_len == REPORT_LEN
            && c.supports_report(REPORT_ID, false)
            && c.supports_report(REPORT_ID, true)
    });
    let collection = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    let mut handle = collection.open()?;
    if mchose {
        if any_keyboard_key_pressed() { return None; }
        return query(&mut handle, CMD_BATTERY, BATTERY_TIMEOUT, parse_mchose_keyboard);
    }
    let mut charging_verified = !shared_by;
    if !shared_by && !vgn_v98_pro_v3 {
        match query(&mut handle, CMD_ONLINE, ONLINE_TIMEOUT, parse_online) {
            Some(true) => {}
            None if instance.starts_with(r"USB\VID_3554&PID_FA09\")
                && !any_keyboard_key_pressed() => {
                // 在线查询未回应时，先用原厂型号码确认已知的共用接收器。
                query(&mut handle, CMD_IDENTITY, ONLINE_TIMEOUT, parse_shared_keyboard_identity)?;
                charging_verified = false;
            }
            _ => return None,
        }
    }
    // 固件在响应 0x4A 配置查询期间可能丢失同时刻的按键抬起包，按键按下时跳过本轮读取。
    if any_keyboard_key_pressed() {
        return None;
    }
    let (level, charging) = query(&mut handle, CMD_BATTERY, BATTERY_TIMEOUT, parse_battery)?;
    Some((level, charging.filter(|_| charging_verified)))
}

fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |sum, &byte| sum.wrapping_add(byte))
}

fn request(command: u8) -> [u8; REPORT_LEN] {
    let mut frame = [0u8; REPORT_LEN];
    frame[0] = REPORT_ID;
    frame[1] = command;
    frame[2] = 0x01;
    frame[19] = checksum(&frame[..19]);
    frame
}

fn valid_frame(report: &[u8], command: u8) -> Option<&[u8]> {
    let frame = report.get(..REPORT_LEN)?;
    if report[REPORT_LEN..].iter().any(|&byte| byte != 0) {
        return None;
    }
    if frame[0] != REPORT_ID
        || (frame[1] & 0x7f) != command
        || (frame[2] & 0x80) != 0
        || !(1..=14).contains(&(frame[4] & 0x0f))
        || frame[19] != checksum(&frame[..19])
    {
        return None;
    }
    Some(frame)
}

fn parse_online(report: &[u8]) -> Option<bool> {
    let frame = valid_frame(report, CMD_ONLINE)?;
    Some(frame[5] != 0)
}

fn parse_shared_keyboard_identity(report: &[u8]) -> Option<()> {
    // LEOBOG ONE 的 Dev/kb/A75/KB.ini 中定义的 Psd。
    // https://www.leobog.com/drive/
    // 迈从旧款型号表中的 Z75 Psd。Z75S 的型号码不同。
    // https://github.com/BochengYao/MCHOSE-Keyboard-Battery/blob/main/src/ModelTable.h
    let frame = valid_frame(report, CMD_IDENTITY)?;
    (frame[1..4] == [CMD_IDENTITY, 1, 0]
        && (frame[4] & 0x0f) >= 6
        && matches!(&frame[5..11], [3, 0, 0, 0, 0, 0x65] | [0x0a, 0, 0, 0, 0, 1]))
        .then_some(())
}

// 与随附的 mchose_kb.py 一致，低半字节 1 并不表示正在充电。
fn parse_mchose_keyboard(report: &[u8]) -> Option<(u8, Option<bool>)> {
    let frame = valid_frame(report, CMD_BATTERY)?;
    if report.len() != REPORT_LEN || frame[..5] != [REPORT_ID, CMD_BATTERY, 1, 0, 2] || frame[5] > 100 {
        return None;
    }
    let charging = match frame[6] >> 4 {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    };
    Some((frame[5], charging))
}

fn parse_battery(report: &[u8]) -> Option<(u8, Option<bool>)> {
    let frame = valid_frame(report, CMD_BATTERY)?;
    let payload_len = frame[4] & 0x0f;
    let level = frame[5];
    if !(1..=100).contains(&level) {
        return None;
    }
    let charging = if payload_len >= 2 {
        match frame[6] {
            0x01 => Some(false),
            0x02 | 0x10 => Some(true),
            _ => None,
        }
    } else {
        None
    };
    Some((level, charging))
}

fn query<T>(
    handle: &mut Handle,
    command: u8,
    timeout: Duration,
    parse: impl Fn(&[u8]) -> Option<T>,
) -> Option<T> {
    let deadline = Instant::now() + timeout;
    if !handle.write(&request(command), deadline) {
        return None;
    }
    while Instant::now() < deadline {
        if let Some(value) = parse(&handle.read(deadline)?) {
            return Some(value);
        }
    }
    None
}

fn any_keyboard_key_pressed() -> bool {
    for vk in 0x08..=0xfe {
        let state = unsafe { GetAsyncKeyState(vk) } as u16;
        if (state & 0x8000) != 0 {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mchose_2001_checks_frame_and_reads_the_high_charging_nibble() {
        let mut frame = [0u8; REPORT_LEN];
        frame[..7].copy_from_slice(&[0x13, 0x4a, 1, 0, 2, 76, 1]);
        frame[19] = 0xad;
        assert_eq!(parse_mchose_keyboard(&frame), Some((76, Some(false))));
        assert_eq!(parse_mchose_keyboard(&request(CMD_BATTERY)), None);
        frame[6] = 0x10;
        assert_eq!(parse_mchose_keyboard(&frame), None);
        frame[19] = checksum(&frame[..19]);
        assert_eq!(parse_mchose_keyboard(&frame), Some((76, Some(true))));
        frame[5] = 101;
        frame[19] = checksum(&frame[..19]);
        assert_eq!(parse_mchose_keyboard(&frame), None);
    }

    #[test]
    fn shared_keyboard_requires_an_a75_or_z75_model_code() {
        let mut frame = [0; REPORT_LEN];
        // 按 LEOBOG ONE 的 A75 型号指纹组装的回包夹具。
        frame[..11].copy_from_slice(&[0x13, 0x05, 1, 0, 10, 3, 0, 0, 0, 0, 0x65]);
        frame[19] = checksum(&frame[..19]);
        assert_eq!(parse_shared_keyboard_identity(&frame), Some(()));
        assert_eq!(parse_shared_keyboard_identity(&frame[..19]), None);
        assert_eq!(parse_shared_keyboard_identity(&request(0x05)), None);

        for (index, value) in [(1, 0x4a), (2, 0x81), (3, 1), (4, 5), (10, 0xca)] {
            let mut other = frame;
            other[index] = value;
            other[19] = checksum(&other[..19]);
            assert_eq!(parse_shared_keyboard_identity(&other), None);
        }
        frame[19] ^= 1;
        assert_eq!(parse_shared_keyboard_identity(&frame), None);
        frame[5..11].copy_from_slice(&[0x0a, 0, 0, 0, 0, 1]);
        frame[19] = checksum(&frame[..19]);
        assert_eq!(parse_shared_keyboard_identity(&frame), Some(()));
        frame[10] = 9;
        frame[19] = checksum(&frame[..19]);
        assert_eq!(parse_shared_keyboard_identity(&frame), None);
    }

    #[test]
    fn compx_keyboard_formats_requests_and_parses_captured_responses() {
        let req_online = request(CMD_ONLINE);
        assert_eq!(req_online[0], 0x13);
        assert_eq!(req_online[1], 0x07);
        assert_eq!(req_online[2], 0x01);
        assert_eq!(req_online[19], 0x1b);

        let req_batt = request(CMD_BATTERY);
        assert_eq!(req_batt[1], 0x4a);
        assert_eq!(req_batt[19], 0x5e);

        // Windows 11 实测前行者 GS98 抓包样本。
        let online = [
            0x13, 0x07, 0x01, 0x00, 0x01, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x1d,
        ];
        let offline = [
            0x13, 0x07, 0x01, 0x00, 0x01, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x1c,
        ];
        let batt_95 = [
            0x13, 0x4a, 0x01, 0x00, 0x02, 0x5f, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xc0,
        ];
        let charging_100 = [
            0x13, 0x4a, 0x01, 0x00, 0x02, 0x64, 0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xd4,
        ];

        assert_eq!(parse_online(&online), Some(true));
        assert_eq!(parse_online(&offline), Some(false));
        assert_eq!(parse_battery(&batt_95), Some((95, Some(false))));
        assert_eq!(parse_battery(&charging_100), Some((100, Some(true))));

        let mut bad_crc = batt_95;
        bad_crc[19] ^= 0x01;
        assert_eq!(parse_battery(&bad_crc), None);

        let mut err_bit = batt_95;
        err_bit[2] = 0x81;
        err_bit[19] = checksum(&err_bit[..19]);
        assert_eq!(parse_battery(&err_bit), None);

        let mut zero_level = batt_95;
        zero_level[5] = 0;
        zero_level[19] = checksum(&zero_level[..19]);
        assert_eq!(parse_battery(&zero_level), None);

        let mut over_level = batt_95;
        over_level[5] = 101;
        over_level[19] = checksum(&over_level[..19]);
        assert_eq!(parse_battery(&over_level), None);

        let push_0a = [
            0x13, 0x0a, 0x01, 0x00, 0x02, 0x02, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x23,
        ];
        assert_eq!(parse_online(&push_0a), None);
        assert_eq!(parse_battery(&push_0a), None);

        let psd_05 = [
            0x13, 0x05, 0x01, 0x00, 0x0a, 0x03, 0, 0, 0, 0x01, 0xf4, 0x01, 0, 0, 0, 0, 0, 0, 0,
            0x1c,
        ];
        assert_eq!(parse_battery(&psd_05), None);
    }
}
