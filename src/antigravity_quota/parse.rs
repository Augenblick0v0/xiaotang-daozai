use serde_json::Value;

use super::{UsageGroup, UsageWindow};
use crate::quota::Window;

const FIVE_HOURS: i64 = 5 * 60 * 60;
const WEEKLY: i64 = 7 * 24 * 60 * 60;

pub(super) struct Usage {
    pub windows: Vec<Window>,
    pub groups: Vec<UsageGroup>,
}

fn report_data<'a>(report: &'a Value, name: &str) -> Option<&'a Value> {
    let command = report.get("command")?;
    if report["status"].as_str() != Some("SUCCESS")
        || report["num_turns"].as_u64() != Some(0)
        || report
            .pointer("/usage/total_tokens")
            .is_some_and(|value| value.as_u64() != Some(0))
        || command["name"].as_str() != Some(name)
    {
        return None;
    }
    command.get("data").filter(|data| data.is_object())
}

fn display_text(value: &Value) -> Option<&str> {
    let text = value.as_str()?.trim();
    (!text.is_empty() && text.chars().count() <= 128 && !text.chars().any(char::is_control))
        .then_some(text)
}

fn known_bucket<'a>(id: &str, group_name: Option<&'a str>) -> Option<(&'static str, &'a str, i64)> {
    let partner = match group_name {
        Some(name) if name.eq_ignore_ascii_case("Claude models") => "Claude",
        Some(name) if !name.eq_ignore_ascii_case("Claude and GPT models") => name,
        _ => "Claude/GPT",
    };
    match id {
        "gemini-5h" => Some(("gemini", "Gemini", FIVE_HOURS)),
        "gemini-weekly" => Some(("gemini", "Gemini", WEEKLY)),
        "3p-5h" => Some(("third_party", partner, FIVE_HOURS)),
        "3p-weekly" => Some(("third_party", partner, WEEKLY)),
        "gemini-argon-5h" => Some(("argon", "Argon", FIVE_HOURS)),
        "gemini-argon-wtu-weekly" | "gemini-argon-weekly" => Some(("argon", "Argon", WEEKLY)),
        _ => None,
    }
}

pub(super) fn usage(report: &Value) -> Result<Usage, String> {
    let invalid = "Antigravity CLI 未返回有效的额度报告";
    let data = report_data(report, "usage").ok_or(invalid)?;
    let groups = match data.get("groups") {
        None | Some(Value::Null) => &[][..],
        Some(groups) => groups.as_array().ok_or(invalid)?.as_slice(),
    };
    let mut windows = Vec::new();
    let mut parsed_groups = Vec::new();
    for group in groups {
        let Some(buckets) = group["buckets"].as_array() else {
            continue;
        };
        let group_name = display_text(&group["name"]);
        let group_id = buckets.iter().find_map(|bucket| {
            known_bucket(bucket["id"].as_str()?, group_name).map(|(id, _, _)| id.to_owned())
        }).or_else(|| display_text(&group["id"]).map(str::to_owned));
        let mut parsed_windows = Vec::new();
        for bucket in buckets {
            let Some(id) = display_text(&bucket["id"]) else {
                continue;
            };
            let known = known_bucket(id, group_name);
            let cadence = display_text(&bucket["window"]);
            let seconds = match cadence {
                Some("5h") => Some(FIVE_HOURS),
                Some("weekly") => Some(WEEKLY),
                Some(_) => None,
                None => known.map(|(_, _, seconds)| seconds),
            };
            let period_label = match seconds {
                Some(FIVE_HOURS) => Some("5 小时"),
                Some(WEEKLY) => Some("本周"),
                _ => cadence,
            };
            let bucket_name = display_text(&bucket["name"]);
            let label = if let Some((_, pool, _)) = known {
                format!("{pool} {}", period_label.or(bucket_name).unwrap_or("额度"))
            } else if let Some(group_name) = group_name {
                let detail = bucket_name.or(period_label).unwrap_or(id);
                if group_name == detail {
                    group_name.to_owned()
                } else {
                    format!("{group_name} · {detail}")
                }
            } else {
                bucket_name.unwrap_or(id).to_owned()
            };
            let reset = bucket["reset_time"]
                .as_str()
                .and_then(|time| chrono::DateTime::parse_from_rfc3339(time).ok())
                .map(|time| time.timestamp())
                .filter(|&time| time > 0);
            let disabled = bucket["disabled"].as_bool() == Some(true);
            let remaining = bucket["remaining_fraction"]
                .as_f64()
                .filter(|fraction| !disabled && (0.0..=1.0).contains(fraction))
                .map(|fraction| {
                    // 转成 f32 时保留极小正数与真正耗尽的区别。
                    if fraction > 0.0 {
                        ((fraction * 100.0) as f32).max(f32::MIN_POSITIVE)
                    } else {
                        0.0
                    }
                });
            let amount = bucket["remaining_amount"]
                .as_f64()
                .filter(|amount| !disabled && amount.is_finite() && *amount >= 0.0);
            parsed_windows.push(UsageWindow {
                id: if id == "gemini-argon-wtu-weekly" { "gemini-argon-weekly" } else { id }.to_owned(),
                label: label.clone(),
                seconds,
                reset,
                remaining_pct: remaining,
                remaining_amount: amount,
                disabled,
            });

            if let Some(remaining) = remaining {
                windows.push(Window {
                    label,
                    seconds,
                    remaining,
                    reset,
                    amount: None,
                });
            }
        }
        if !parsed_windows.is_empty() {
            parsed_windows.sort_by_key(|window| window.seconds.unwrap_or(i64::MAX));
            parsed_groups.push(UsageGroup {
                id: group_id,
                name: group_name.map(str::to_owned),
                windows: parsed_windows,
            });
        }
    }
    windows.sort_by(|left, right| {
        left.remaining.total_cmp(&right.remaining).then_with(|| {
            left.seconds
                .unwrap_or(i64::MAX)
                .cmp(&right.seconds.unwrap_or(i64::MAX))
        })
    });
    parsed_groups.sort_by_key(|group| match group.id.as_deref() {
        Some("gemini") => 0,
        Some("third_party") => 1,
        _ => 2,
    });
    Ok(Usage {
        windows,
        groups: parsed_groups,
    })
}

pub(super) fn credits(report: &Value) -> Option<f64> {
    report_data(report, "credits")?["remaining_credits"]
        .as_f64()
        .filter(|balance| balance.is_finite() && *balance >= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn report(name: &str, data: Value) -> Value {
        json!({
            "status": "SUCCESS",
            "num_turns": 0,
            "usage": { "total_tokens": 0 },
            "command": { "name": name, "data": data }
        })
    }

    #[test]
    fn verified_report_without_groups_is_distinct_from_invalid_shape() {
        let result = usage(&report("usage", json!({"description": "No quota details"}))).unwrap();
        assert!(result.windows.is_empty());
        assert!(result.groups.is_empty());
        assert!(usage(&report("usage", json!({"groups": 0}))).is_err());
    }

    #[test]
    fn weekly_only_report_keeps_both_pools_without_inventing_windows() {
        let result = usage(&report(
            "usage",
            json!({
                "groups": [
                    {"name": "Gemini Models", "buckets": [
                        {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.875,
                         "reset_time": "2026-11-26T22:16:37Z"}
                    ]},
                    {"name": "Claude and GPT models", "buckets": [
                        {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.625}
                    ]}
                ]
            }),
        ))
        .unwrap();

        assert_eq!(result.windows.len(), 2);
        assert_eq!(result.windows[0].label, "Claude/GPT 本周");
        assert_eq!(result.windows[0].remaining, 62.5);
        assert_eq!(result.windows[0].reset, None);
        assert_eq!(result.windows[1].label, "Gemini 本周");
        assert_eq!(result.windows[1].seconds, Some(WEEKLY));
        assert_eq!(result.windows[1].remaining, 87.5);
        assert_eq!(result.windows[1].reset, Some(1_795_731_397));
        assert_eq!(result.groups.iter().map(|group| group.windows.len()).sum::<usize>(), 2);
    }

    #[test]
    fn third_party_windows_follow_the_reported_group_name() {
        for (name, expected) in [
            (Some("Claude models"), "Claude"),
            (Some("Partner pool"), "Partner pool"),
            (None, "Claude/GPT"),
        ] {
            let result = usage(&report(
                "usage",
                json!({
                    "groups": [{"name": name, "buckets": [
                        {"id": "3p-5h", "remaining_fraction": 0.5},
                        {"id": "3p-weekly", "disabled": true}
                    ]}]
                }),
            ))
            .unwrap();
            assert_eq!(result.windows[0].label, format!("{expected} 5 小时"));
            assert_eq!(result.groups[0].windows[1].label, format!("{expected} 本周"));
        }
    }

    #[test]
    fn keeps_distinct_model_pools_and_sorts_urgent_windows_first() {
        let result = usage(&report(
            "usage",
            json!({
                "groups": [
                    {"name": "Gemini Models", "buckets": [
                        {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.25},
                        {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.25}
                    ]},
                    {"name": "Claude and GPT models", "buckets": [
                        {"id": "3p-weekly", "window": "weekly", "remaining_fraction": 0.0},
                        {"id": "3p-5h", "window": "5h", "remaining_fraction": 1.0}
                    ]},
                    {"name": "Gemini 4 Argon", "buckets": [
                        {"id": "gemini-argon-wtu-weekly", "remaining_fraction": 0.1}
                    ]},
                    {"name": "Future Pool", "buckets": [
                        {"id": "future-monthly", "name": "Monthly Allowance", "window": "monthly",
                         "remaining_fraction": 0.125}
                    ]}
                ]
            }),
        ))
        .unwrap();

        let labels: Vec<_> = result
            .windows
            .iter()
            .map(|window| window.label.as_str())
            .collect();
        assert_eq!(
            labels,
            [
                "Claude/GPT 本周",
                "Argon 本周",
                "Future Pool · Monthly Allowance",
                "Gemini 5 小时",
                "Gemini 本周",
                "Claude/GPT 5 小时"
            ]
        );
        assert_eq!(result.windows[0].remaining, 0.0);
        assert_eq!(result.windows[2].seconds, None);
        assert_eq!(result.windows[3].seconds, Some(FIVE_HOURS));
        assert_eq!(result.groups[2].windows[0].id, "gemini-argon-weekly");
    }

    #[test]
    fn unavailable_buckets_keep_reset_without_fabricating_zero() {
        let result = usage(&report(
            "usage",
            json!({
                "groups": [{"buckets": [
                    {"id": "disabled", "disabled": true, "remaining_fraction": 0,
                     "reset_time": "2026-11-27T06:16:37+08:00"},
                    {"id": "missing"},
                    {"id": "invalid", "remaining_fraction": 1.2, "reset_time": "invalid"},
                    {"id": "tiny", "remaining_fraction": 1e-100}
                ]}]
            }),
        ))
        .unwrap();

        assert_eq!(result.windows.len(), 1);
        assert!(result.windows[0].remaining > 0.0);
        let windows = &result.groups[0].windows;
        assert_eq!(windows.len(), 4);
        assert_eq!(windows[0].label, "disabled");
        assert!(windows[0].disabled);
        assert_eq!(windows[0].reset, Some(1_795_731_397));
        assert!(!windows[1].disabled);
        assert_eq!(windows[1].remaining_pct, None);
        assert_eq!(windows[2].reset, None);
    }

    #[test]
    fn accepts_empty_usage_but_rejects_wrong_command_or_model_output() {
        let data = json!({"groups": []});
        let mut input = report("usage", data.clone());
        assert!(usage(&input).unwrap().windows.is_empty());
        assert!(usage(&report("credits", data)).is_err());
        input["num_turns"] = json!(1);
        assert!(usage(&input).is_err());
        input["num_turns"] = json!(0);
        input["usage"]["total_tokens"] = json!(1);
        assert!(usage(&input).is_err());
        input["usage"]["total_tokens"] = json!(0);
        input["status"] = json!("ERROR");
        assert!(usage(&input).is_err());
    }

    #[test]
    fn exposes_stable_groups_and_amounts_without_fabricating_percentages() {
        let result = usage(&report("usage", json!({"groups": [
            {"name": "Claude models", "buckets": [
                {"id": "3p-5h", "remaining_amount": 12.5},
                {"id": "3p-weekly", "remaining_amount": 0, "disabled": true}
            ]},
            {"id": "other", "name": "Other models", "buckets": [
                {"id": "other-weekly", "window": "weekly", "remaining_fraction": 0}
            ]}
        ]}))).unwrap();
        assert_eq!(result.groups[0].id.as_deref(), Some("third_party"));
        assert_eq!(result.groups[0].windows[0].id, "3p-5h");
        assert_eq!(result.groups[0].windows[0].remaining_amount, Some(12.5));
        assert_eq!(result.groups[0].windows[0].remaining_pct, None);
        assert!(result.groups[0].windows[1].disabled);
        assert_eq!(result.groups[0].windows[1].remaining_amount, None);
        assert_eq!(result.groups[1].id.as_deref(), Some("other"));
        assert_eq!(result.windows.len(), 1);
        assert_eq!(result.windows[0].remaining, 0.0);
    }

    #[test]
    fn credits_only_accepts_the_explicit_remaining_balance() {
        assert_eq!(
            credits(&report("credits", json!({"remaining_credits": 420.5}))),
            Some(420.5)
        );
        assert_eq!(
            credits(&report("credits", json!({"remaining_credits": 0}))),
            Some(0.0)
        );
        assert_eq!(
            credits(&report("credits", json!({"remaining_credits": -1}))),
            None
        );
        assert_eq!(credits(&report("credits", json!({"balance": 999}))), None);
        assert_eq!(
            credits(&report("usage", json!({"remaining_credits": 999}))),
            None
        );
    }
}
