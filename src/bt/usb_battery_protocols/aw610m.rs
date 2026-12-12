//! Alienware AW610M 2.4G 接收器的电量查询。
//! 报告格式与实机样本见 https://github.com/ferloom/Wireless-Device-Battery-Monitor/issues/1069

use super::super::usb_hid;
use std::time::{Duration, Instant};

const RECEIVER: &str = r"USB\VID_0461&PID_4EC0\";
const REPORT_LEN: usize = 65;
const QUERY: [u8; 3] = [0, 0xc0, 0x0a];
const REPLY_WINDOW: Duration = Duration::from_millis(300);

pub(super) fn read(instance: &str) -> Option<(u8, Option<bool>)> {
    let instance = instance.strip_prefix("usb:").unwrap_or(instance);
    if !instance.starts_with(RECEIVER) {
        return None;
    }

    let mut candidates = usb_hid::collections(instance).into_iter().filter(|c| {
        (c.interface, c.usage_page, c.usage) == (Some(2), 0xff00, 1)
            && (c.input_len, c.output_len, c.feature_len) == (REPORT_LEN, REPORT_LEN, 0)
    });
    let collection = candidates.next()?;
    if candidates.next().is_some() {
        return None;
    }

    let mut handle = collection.open()?;
    for _ in 0..3 {
        let deadline = Instant::now() + REPLY_WINDOW;
        if !handle.write(&QUERY, deadline) {
            return None;
        }
        while Instant::now() < deadline {
            let Some(report) = handle.read(deadline) else {
                break;
            };
            // 接收器尚未准备好时会先返回短帧，继续等有效的状态回包。
            if let Some(reading) = parse_reply(&report) {
                return Some(reading);
            }
        }
    }
    None
}

fn parse_reply(report: &[u8]) -> Option<(u8, Option<bool>)> {
    let payload = report.strip_prefix(&[0]).unwrap_or(report);
    match payload {
        [0xc0, 0x0a, 4, 0, 1, 0x46, charge @ 0..=1, 0, _, 2, level @ 1..=100, ..] => {
            Some((*level, Some(*charge == 1)))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aw610m_reads_captured_level_with_and_without_report_id() {
        let battery = [0, 0xc0, 0x0a, 4, 0, 1, 0x46, 0, 0, 0xe2, 2, 0x42];
        let charging = [0, 0xc0, 0x0a, 4, 0, 1, 0x46, 1, 0, 0xec, 2, 0x42];
        assert_eq!(parse_reply(&battery), Some((66, Some(false))));
        assert_eq!(parse_reply(&charging[1..]), Some((66, Some(true))));
    }

    #[test]
    fn aw610m_ignores_unready_truncated_and_invalid_reports() {
        assert_eq!(parse_reply(&[0, 0xc0, 0x0a, 3, 0, 1, 0xfa, 3]), None);
        let mut frame = [0, 0xc0, 0x0a, 4, 0, 1, 0x46, 0, 0, 0xf1, 2, 100];
        assert_eq!(parse_reply(&frame), Some((100, Some(false))));
        assert_eq!(parse_reply(&frame[..11]), None);
        for invalid_level in [0, 101, 0xff] {
            frame[11] = invalid_level;
            assert_eq!(parse_reply(&frame), None);
        }
        frame[11] = 66;
        frame[7] = 2;
        assert_eq!(parse_reply(&frame), None);
        frame[7] = 0;
        frame[6] = 0x45;
        assert_eq!(parse_reply(&frame), None);
    }

    #[test]
    fn aw610m_does_not_query_the_wired_variant_or_other_receivers() {
        assert_eq!(read(r"usb:USB\VID_0461&PID_4E9D\FIXTURE"), None);
        assert_eq!(read(r"usb:USB\VID_0461&PID_4EC0&MI_02\FIXTURE"), None);
        assert_eq!(read(r"usb:USB\VID_0461&PID_4EC1\FIXTURE"), None);
    }
}
