use chrono::DateTime;
use serde_json::Value;

/// Normalize positive seconds, milliseconds and RFC 3339 dates. Keep
/// out-of-range sentinels out of the UI and the JSON response alike.
pub(crate) fn parse_reset(value: &Value) -> Option<u64> {
    let epoch = |v: &Value| v.as_u64().or_else(|| v.as_str()?.trim().parse().ok());
    let seconds = if let Some(seconds) = value.get("seconds") {
        epoch(seconds)?
    } else if let Some(raw) = epoch(value) {
        if raw >= 100_000_000_000 {
            raw / 1_000
        } else {
            raw
        }
    } else {
        let date = DateTime::parse_from_rfc3339(value.as_str()?.trim()).ok()?;
        u64::try_from(date.timestamp()).ok()?
    };
    // RFC 3339 years end at 9999-12-31 23:59:59 UTC.
    (1..=253_402_300_799).contains(&seconds).then_some(seconds)
}
