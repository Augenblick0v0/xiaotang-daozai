//! 读取 Apple Continuity 邻近配对广播中的公开电量字段。

pub(super) const APPLE_COMPANY_ID: u16 = 0x004c;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Battery {
    pub percent: u8,
    pub charging: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct Batteries {
    pub left: Option<Battery>,
    pub right: Option<Battery>,
    pub case: Option<Battery>,
    pub headset: Option<Battery>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Advertisement {
    pub model: u16,
    pub batteries: Batteries,
}

fn is_headset(model: u16) -> bool {
    matches!(model, 0x200a | 0x201f | 0x202d)
}

pub(super) fn supports_model(model: u16) -> bool {
    is_headset(model)
        || matches!(
            model,
            0x2002
                | 0x200e
                | 0x200f
                | 0x2013
                | 0x2014
                | 0x2019
                | 0x201b
                | 0x2024
                | 0x2027
                | 0x2030
                | 0x2036
        )
}

fn level(step: u8, charging: bool) -> Option<Battery> {
    (step <= 10).then_some(Battery {
        percent: step * 10,
        charging,
    })
}

// Continuity 使用 TLV，WinRT 已从数据中拆出厂商 ID。
pub(super) fn parse(mut data: &[u8]) -> Option<Advertisement> {
    while let [kind, length, rest @ ..] = data {
        let (body, remaining) = rest.split_at_checked(usize::from(*length))?;
        if *kind == 0x07 {
            return parse_pairing(body);
        }
        data = remaining;
    }
    None
}

fn parse_pairing(body: &[u8]) -> Option<Advertisement> {
    // 公开布局参见 PoPETs 2020/1 Celosia 与 Cunche 的论文图 5。
    // 只读取型号、耳机方向及电量，忽略尾部加密字段。
    if body.len() != 25 || body[0] != 0x01 {
        return None;
    }
    let model = u16::from_le_bytes([body[1], body[2]]);
    if !supports_model(model) {
        return None;
    }

    let earbud_levels = body[4];
    let charging_and_case_level = body[5];
    let first = level(earbud_levels & 0x0f, charging_and_case_level & 0x10 != 0);
    let second = level(earbud_levels >> 4, charging_and_case_level & 0x20 != 0);
    let batteries = if is_headset(model) {
        Batteries {
            headset: first.or(second),
            ..Batteries::default()
        }
    } else {
        // 广播的低半字节描述发送侧，方向位为 1 时表示左侧。
        let (left, right) = if body[3] & 0x20 != 0 {
            (first, second)
        } else {
            (second, first)
        };
        let case = level(
            charging_and_case_level & 0x0f,
            charging_and_case_level & 0x40 != 0,
        );
        Batteries {
            left,
            right,
            case,
            headset: None,
        }
    };
    Some(Advertisement { model, batteries })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairing(model: u16, flags: u8, buds: u8, case_and_charging: u8) -> [u8; 27] {
        let mut bytes = [0; 27];
        let [low, high] = model.to_le_bytes();
        bytes[..8].copy_from_slice(&[0x07, 25, 0x01, low, high, flags, buds, case_and_charging]);
        bytes
    }

    #[test]
    fn airpods_levels_and_charging_follow_the_broadcast_side() {
        let left = Some(Battery {
            percent: 80,
            charging: true,
        });
        let right = Some(Battery {
            percent: 40,
            charging: false,
        });
        let case = Some(Battery {
            percent: 100,
            charging: true,
        });
        let expected = Advertisement {
            model: 0x2024,
            batteries: Batteries {
                left,
                right,
                case,
                headset: None,
            },
        };
        assert_eq!(parse(&pairing(0x2024, 0x20, 0x48, 0x5a)), Some(expected));
        assert_eq!(parse(&pairing(0x2024, 0x00, 0x84, 0x6a)), Some(expected));
    }

    #[test]
    fn airpods_keeps_zero_and_ignores_unavailable_levels() {
        let advertisement = parse(&pairing(0x200e, 0x20, 0xf0, 0x4b)).unwrap();
        assert_eq!(
            advertisement.batteries,
            Batteries {
                left: Some(Battery {
                    percent: 0,
                    charging: false
                }),
                ..Batteries::default()
            }
        );
    }

    #[test]
    fn airpods_max_uses_one_headset_battery() {
        for model in [0x200a, 0x201f, 0x202d] {
            let advertisement = parse(&pairing(model, 0, 0x7f, 0x25)).unwrap();
            assert_eq!(
                advertisement.batteries,
                Batteries {
                    headset: Some(Battery {
                        percent: 70,
                        charging: true
                    }),
                    ..Batteries::default()
                }
            );
        }
    }

    #[test]
    fn airpods_rejects_short_frames_and_unsupported_models() {
        let bytes = pairing(0x2014, 0x20, 0x56, 0x01);
        for end in 0..bytes.len() {
            assert_eq!(parse(&bytes[..end]), None);
        }
        let mut wrong = bytes;
        wrong[1] = 0x18;
        assert_eq!(parse(&wrong), None);
        wrong = bytes;
        wrong[0] = 0x10;
        assert_eq!(parse(&wrong), None);
        assert_eq!(parse(&pairing(0x2003, 0, 0x80, 0)), None);
    }
}
