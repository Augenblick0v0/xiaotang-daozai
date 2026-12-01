//! HTTPS 报表来源的公开协议头与 UTC 时间参数。
use chrono::{DateTime, Datelike, SecondsFormat, Utc};
use std::collections::BTreeMap;

pub(super) fn read_headers<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct Headers;
    impl<'de> serde::de::Visitor<'de> for Headers {
        type Value = BTreeMap<String, String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("没有重复名称的公开请求头")
        }
        fn visit_map<A: serde::de::MapAccess<'de>>(
            self,
            mut input: A,
        ) -> Result<Self::Value, A::Error> {
            let mut headers = BTreeMap::new();
            while let Some((name, value)) = input.next_entry()? {
                if headers.insert(name, value).is_some() {
                    return Err(serde::de::Error::custom("公开请求头名称重复"));
                }
            }
            Ok(headers)
        }
    }
    deserializer.deserialize_map(Headers)
}

pub(super) fn valid_headers(headers: &BTreeMap<String, String>) -> bool {
    let mut names = std::collections::BTreeSet::new();
    headers.len() <= 2
        && headers.iter().all(|(name, value)| {
            let name = name.to_ascii_lowercase();
            matches!(name.as_str(), "anthropic-version" | "anthropic-beta")
                && names.insert(name)
                && (1..=128).contains(&value.len())
                && value.trim() == value
                && value.bytes().all(|b| (b' '..=b'~').contains(&b))
        })
}

pub(super) fn time_value(key: &str, now: DateTime<Utc>) -> Option<String> {
    let date = now.date_naive();
    let timestamp = match key {
        "nowUnix" | "nowIso" => now,
        "dayStartUnix" | "dayStartIso" => date.and_hms_opt(0, 0, 0)?.and_utc(),
        "monthStartUnix" | "monthStartIso" => date.with_day(1)?.and_hms_opt(0, 0, 0)?.and_utc(),
        _ => return None,
    };
    Some(if key.ends_with("Unix") {
        timestamp.timestamp().to_string()
    } else {
        timestamp.to_rfc3339_opts(SecondsFormat::Secs, true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_headers_allow_only_bounded_protocol_versions() {
        let headers = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        assert!(valid_headers(&headers(&[
            ("Anthropic-Version", "2023-06-01"),
            ("anthropic-beta", "usage-analytics")
        ])));
        for (key, value) in [
            ("Authorization", "test"),
            ("Host", "other"),
            ("Cookie", "test"),
            ("x-api-key", "test"),
            ("anthropic-beta", ""),
            ("anthropic-beta", " x"),
            ("anthropic-beta", "x\r\ny"),
            ("anthropic-beta", "试"),
        ] {
            assert!(!valid_headers(&headers(&[(key, value)])));
        }
        assert!(!valid_headers(&headers(&[
            ("anthropic-beta", "a"),
            ("Anthropic-Beta", "b")
        ])));
        assert!(!valid_headers(&headers(&[(
            "anthropic-beta",
            &"a".repeat(129)
        )])));
        let mut repeated =
            serde_json::Deserializer::from_str(r#"{"anthropic-beta":"a","anthropic-beta":"b"}"#);
        assert!(read_headers(&mut repeated).is_err());
    }
}
