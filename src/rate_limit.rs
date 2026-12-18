//! 429 reset-time extraction from response headers and provider bodies.

use crate::config::UpstreamKind;
use reqwest::header::HeaderMap;
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};

/// Current Unix time in seconds.
pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Reset time (Unix epoch seconds) advertised by a 429 response, if any.
/// Precedence: Retry-After, provider headers, Codex error body.
pub fn reset_at_from_http(
    kind: UpstreamKind,
    headers: &HeaderMap,
    body: &Value,
    now: u64,
) -> Option<u64> {
    retry_after(headers, now)
        .or_else(|| provider_headers(kind, headers, now))
        .or_else(|| codex_body(body, now))
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok().map(str::trim)
}

fn retry_after(headers: &HeaderMap, now: u64) -> Option<u64> {
    let value = header_str(headers, "retry-after")?;
    if let Ok(seconds) = value.parse::<u64>() {
        if seconds == 0 {
            return None;
        }
        return now.checked_add(seconds).filter(|at| *at > now);
    }
    let ts = chrono::DateTime::parse_from_rfc2822(value)
        .ok()?
        .timestamp();
    (ts > now as i64).then_some(ts as u64)
}

fn provider_headers(kind: UpstreamKind, headers: &HeaderMap, now: u64) -> Option<u64> {
    match kind {
        UpstreamKind::Openrouter => {
            if let Some(ms) =
                header_str(headers, "x-ratelimit-reset").and_then(|v| v.parse::<u64>().ok())
            {
                let seconds = ms / 1000;
                if seconds > now {
                    return Some(seconds);
                }
            }
            openai_reset_headers(headers, now)
        }
        UpstreamKind::Anthropic => anthropic_reset_headers(headers, now),
        UpstreamKind::Openai
        | UpstreamKind::Minimax
        | UpstreamKind::Zai
        | UpstreamKind::Nvidia
        | UpstreamKind::OpencodeGo => openai_reset_headers(headers, now),
        UpstreamKind::OpenAiCodex => None,
    }
}

fn anthropic_reset_headers(headers: &HeaderMap, now: u64) -> Option<u64> {
    headers
        .iter()
        .filter(|(name, _)| {
            let name = name.as_str();
            name.starts_with("anthropic-ratelimit-") && name.ends_with("-reset")
        })
        .filter_map(|(_, value)| value.to_str().ok())
        .filter_map(|value| chrono::DateTime::parse_from_rfc3339(value.trim()).ok())
        .map(|dt| dt.timestamp())
        .filter(|ts| *ts > now as i64)
        .max()
        .map(|ts| ts as u64)
}

fn openai_reset_headers(headers: &HeaderMap, now: u64) -> Option<u64> {
    headers
        .iter()
        .filter(|(name, _)| name.as_str().starts_with("x-ratelimit-reset-"))
        .filter_map(|(_, value)| value.to_str().ok())
        .filter_map(parse_duration_secs)
        .filter_map(|seconds| now.checked_add(seconds))
        .filter(|at| *at > now)
        .max()
}

/// Parse an OpenAI-compatible duration such as "6m0s", "1h2m3s", or "17ms".
fn parse_duration_secs(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut total = 0f64;
    while i < bytes.len() {
        let num_start = i;
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
            i += 1;
        }
        if num_start == i {
            return None;
        }
        let value: f64 = s[num_start..i].parse().ok()?;
        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let factor = match &s[unit_start..i] {
            "ms" => 0.001,
            "s" => 1.0,
            "m" => 60.0,
            "h" => 3600.0,
            "d" => 86400.0,
            _ => return None,
        };
        total += value * factor;
    }
    if total.is_finite() && total > 0.0 {
        Some(total.ceil() as u64)
    } else {
        None
    }
}

/// Codex `usage_limit_reached` body: prefer absolute `resets_at`, then
/// `resets_in_seconds` relative to receipt.
fn codex_body(body: &Value, now: u64) -> Option<u64> {
    let error = body.get("error")?;
    if error.get("type").and_then(Value::as_str) != Some("usage_limit_reached") {
        return None;
    }
    if let Some(at) = error.get("resets_at").and_then(Value::as_u64)
        && at > now
    {
        return Some(at);
    }
    let seconds = error.get("resets_in_seconds").and_then(Value::as_u64)?;
    if seconds == 0 {
        return None;
    }
    now.checked_add(seconds).filter(|at| *at > now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::UpstreamKind;
    use reqwest::header::{HeaderMap, HeaderValue};
    use serde_json::json;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                reqwest::header::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    #[test]
    fn retry_after_seconds_is_relative_to_now() {
        let h = headers(&[("retry-after", "7")]);
        assert_eq!(
            reset_at_from_http(UpstreamKind::Openai, &h, &json!({}), 100),
            Some(107)
        );
    }

    #[test]
    fn retry_after_http_date_is_absolute_epoch() {
        let h = headers(&[("retry-after", "Sun, 06 Nov 1994 08:49:37 GMT")]);
        assert_eq!(
            reset_at_from_http(UpstreamKind::Openai, &h, &json!({}), 784_111_700),
            Some(784_111_777)
        );
    }

    #[test]
    fn openrouter_reset_header_is_ms_epoch() {
        let h = headers(&[("x-ratelimit-reset", "1800000000000")]);
        assert_eq!(
            reset_at_from_http(UpstreamKind::Openrouter, &h, &json!({}), 1_700_000_000),
            Some(1_800_000_000)
        );
    }

    #[test]
    fn anthropic_rfc3339_reset_headers_use_latest_future() {
        let h = headers(&[
            ("anthropic-ratelimit-requests-reset", "2030-01-01T00:00:00Z"),
            ("anthropic-ratelimit-tokens-reset", "2030-01-02T00:00:00Z"),
        ]);
        assert_eq!(
            reset_at_from_http(UpstreamKind::Anthropic, &h, &json!({}), 1_700_000_000),
            Some(1_893_542_400)
        );
    }

    #[test]
    fn openai_reset_duration_headers_use_latest_future() {
        let h = headers(&[
            ("x-ratelimit-reset-requests", "6m0s"),
            ("x-ratelimit-reset-tokens", "1m0s"),
        ]);
        assert_eq!(
            reset_at_from_http(UpstreamKind::Openai, &h, &json!({}), 100),
            Some(460)
        );
    }

    #[test]
    fn openai_reset_duration_requests_only() {
        let h = headers(&[("x-ratelimit-reset-requests", "6m0s")]);
        assert_eq!(
            reset_at_from_http(UpstreamKind::Openai, &h, &json!({}), 100),
            Some(460)
        );
    }

    #[test]
    fn codex_resets_at_beats_resets_in_seconds() {
        let body = json!({"error": {
            "type": "usage_limit_reached",
            "resets_at": 1_800_000_000u64,
            "resets_in_seconds": 7922u64
        }});
        assert_eq!(
            reset_at_from_http(
                UpstreamKind::OpenAiCodex,
                &HeaderMap::new(),
                &body,
                1_700_000_000
            ),
            Some(1_800_000_000)
        );
    }

    #[test]
    fn codex_resets_in_seconds_is_relative_to_now() {
        let body = json!({"error": {
            "type": "usage_limit_reached",
            "resets_in_seconds": 7922u64
        }});
        assert_eq!(
            reset_at_from_http(
                UpstreamKind::OpenAiCodex,
                &HeaderMap::new(),
                &body,
                1_700_000_000
            ),
            Some(1_700_007_922)
        );
    }

    #[test]
    fn non_429_and_malformed_values_are_none() {
        let malformed = headers(&[("retry-after", "soon")]);
        assert_eq!(
            reset_at_from_http(UpstreamKind::Openai, &malformed, &json!({}), 100),
            None
        );
        let non_usage = json!({"error": {
            "type": "rate_limit_error",
            "resets_at": 1_800_000_000u64
        }});
        assert_eq!(
            reset_at_from_http(
                UpstreamKind::OpenAiCodex,
                &HeaderMap::new(),
                &non_usage,
                1_700_000_000
            ),
            None
        );
        let past = json!({"error": {
            "type": "usage_limit_reached",
            "resets_at": 1_000_000_000u64
        }});
        assert_eq!(
            reset_at_from_http(
                UpstreamKind::OpenAiCodex,
                &HeaderMap::new(),
                &past,
                1_700_000_000
            ),
            None
        );
    }
}
