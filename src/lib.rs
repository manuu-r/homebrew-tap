//! Reads how much of each agent's quota is left.
//!
//! Each provider talks to its own vendor tooling and hands back the windows it
//! meters; everything downstream is just formatting.

pub mod activity;
pub mod attention;
pub mod claude;
pub mod codex;
pub mod config;
pub mod cursor;
pub mod dashboard;
pub mod executable;
mod reset;

use chrono::{DateTime, Datelike, Local, TimeZone, Utc};
use std::time::{SystemTime, UNIX_EPOCH};

/// One rate-limit window, such as Codex's weekly quota.
#[derive(Clone)]
pub struct Limit {
    pub label: String,
    pub used_percent: f64,
    /// Unix timestamp, in seconds, for the end of this metering window.
    pub resets_at: Option<u64>,
}

impl Limit {
    pub fn remaining_percent(&self) -> u64 {
        (100.0 - self.used_percent).clamp(0.0, 100.0).round() as u64
    }
}

/// One agent's quota.
#[derive(Clone)]
pub struct Usage {
    pub name: &'static str,
    pub limits: Vec<Limit>,
}

impl Usage {
    /// Percentage left in the tightest window, which is the only one that can
    /// actually stop you. Separate model buckets such as Codex Spark do not
    /// replace the provider's main quota in compact summaries.
    pub fn remaining_percent(&self) -> Option<u64> {
        remaining(self.limits.iter().filter(|limit| match self.name {
            "Codex" => codex_bucket(&limit.label).is_none(),
            "Claude" => matches!(limit.label.as_str(), "5-hour" | "Weekly"),
            _ => true,
        }))
        .or_else(|| remaining(self.limits.iter()))
    }
}

fn remaining<'a>(limits: impl Iterator<Item = &'a Limit>) -> Option<u64> {
    limits.map(|limit| limit.remaining_percent()).min()
}

fn codex_bucket(label: &str) -> Option<(&str, &str)> {
    label
        .rsplit_once(" · ")
        .or_else(|| label.strip_prefix("Spark ").map(|window| ("Spark", window)))
}

fn is_spark(limit: &Limit) -> bool {
    limit.label.starts_with("Spark ")
}

fn is_hourly(limit: &Limit) -> bool {
    limit.label.to_ascii_lowercase().contains("hour")
}

/// Compact menu-bar text: Claude's short window and the regular Codex quota.
/// A window with nothing left is omitted. An empty title means every reported
/// window is exhausted; the unavailable line is only for when nothing was read.
pub fn tray_summary(usages: &[Usage]) -> String {
    let readings: Vec<_> = usages
        .iter()
        .filter_map(|usage| {
            let remaining = match usage.name {
                "Claude" => remaining(usage.limits.iter().filter(|limit| is_hourly(limit)))
                    .or_else(|| usage.remaining_percent()),
                _ => usage.remaining_percent(),
            }?;
            Some((usage.name, remaining))
        })
        .collect();
    if readings.is_empty() {
        return "Agent quota unavailable".to_string();
    }
    let parts: Vec<_> = readings
        .into_iter()
        .filter(|(_, remaining)| *remaining > 0)
        .map(|(name, remaining)| format!("{name} {remaining}%"))
        .collect();
    parts.join(", ")
}

/// A provider's compact text rows for plain-text consumers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuotaGroup {
    pub provider: &'static str,
    pub hourly_rows: Vec<String>,
    pub weekly_rows: Vec<String>,
}

/// Format legacy text rows without discarding model or spending limit names.
/// The native popover uses `meter_groups` for its numeric readings.
pub fn quota_groups(usages: &[Usage]) -> Vec<QuotaGroup> {
    let mut groups = Vec::new();

    for usage in usages {
        if usage.name == "Codex" {
            push_quota_group(
                &mut groups,
                "Codex",
                usage.limits.iter().filter(|limit| !is_spark(limit)),
            );
            push_quota_group(
                &mut groups,
                "Codex Spark",
                usage.limits.iter().filter(|limit| is_spark(limit)),
            );
        } else {
            push_quota_group(&mut groups, usage.name, usage.limits.iter());
        }
    }

    groups
}

fn push_quota_group<'a>(
    groups: &mut Vec<QuotaGroup>,
    provider: &'static str,
    limits: impl Iterator<Item = &'a Limit>,
) {
    let mut hourly_rows = Vec::new();
    let mut weekly_rows = Vec::new();

    for limit in limits {
        let raw = limit.label.strip_prefix("Spark ").unwrap_or(&limit.label);
        let label = if raw == "5-hour" { "Hourly" } else { raw };
        let remaining = limit.remaining_percent();
        let percentage_padding = " ".repeat(3 - remaining.to_string().len());
        let row = format!(
            "  {label:<6}  {}  {remaining}%{percentage_padding}  ({})",
            quota_bar(remaining),
            reset_time(limit),
        );
        if is_hourly(limit) {
            hourly_rows.push(row);
        } else {
            weekly_rows.push(row);
        }
    }

    if !hourly_rows.is_empty() || !weekly_rows.is_empty() {
        groups.push(QuotaGroup {
            provider,
            hourly_rows,
            weekly_rows,
        });
    }
}

/// One metered window, kept numeric so the menu bar can draw it as a meter
/// rather than as text pretending to be one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meter {
    pub label: String,
    pub remaining_percent: u64,
    pub resets_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeterGroup {
    pub provider: String,
    pub meters: Vec<Meter>,
}

/// Keep model-specific quotas separate, even when their window lengths match.
pub fn meter_groups(usages: &[Usage]) -> Vec<MeterGroup> {
    let mut groups = Vec::new();
    for usage in usages {
        let mut sections: Vec<MeterGroup> = Vec::new();
        for limit in &usage.limits {
            let (provider, label) = match (usage.name, codex_bucket(&limit.label)) {
                ("Codex", Some((bucket, window))) => (format!("Codex {bucket}"), window),
                _ => (usage.name.to_owned(), limit.label.as_str()),
            };
            let section = match sections.iter_mut().find(|s| s.provider == provider) {
                Some(section) => section,
                None => {
                    sections.push(MeterGroup {
                        provider,
                        meters: vec![],
                    });
                    sections.last_mut().unwrap()
                }
            };
            let mut chars = label.chars();
            let label = match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => "Window".into(),
            };
            section.meters.push(Meter {
                label,
                remaining_percent: limit.remaining_percent(),
                resets_at: limit.resets_at,
            });
        }
        sections.sort_by_key(|section| section.provider != usage.name);
        for section in &mut sections {
            section
                .meters
                .sort_by_key(|m| !m.label.to_ascii_lowercase().contains("hour"));
        }
        groups.extend(sections);
    }
    groups
}

/// Reset dates use the user's local time zone, including across DST changes.
pub fn reset_clock(resets_at: Option<u64>, now: u64) -> String {
    let Some(reset) = resets_at.filter(|t| *t > 0).and_then(timestamp_local) else {
        return "Not reported".into();
    };
    let days = timestamp_local(now).map(|now| (reset.date_naive() - now.date_naive()).num_days());
    reset
        .format(match days {
            Some(0) => "Today, %H:%M",
            Some(1) => "Tomorrow, %H:%M",
            _ => "%a, %b %-d · %H:%M",
        })
        .to_string()
}

/// A countdown complements the exact clock time. An elapsed reset does not
/// mean we can assume the provider has replenished the quota.
pub fn reset_label(resets_at: Option<u64>, now: u64) -> String {
    let Some(reset) = resets_at.filter(|t| *t > 0 && timestamp_local(*t).is_some()) else {
        return String::new();
    };
    let seconds = reset.saturating_sub(now);
    let minutes = seconds.div_ceil(60);
    match seconds {
        0 => "Reset due".into(),
        1..=59 => "in <1m".into(),
        _ if minutes < 60 => format!("in {minutes}m"),
        _ if minutes < 1440 => format!("in {}h {}m", minutes / 60, minutes % 60),
        _ => format!("in {}d {}h", minutes / 1440, minutes % 1440 / 60),
    }
}

fn reset_time(limit: &Limit) -> String {
    let Some(resets_at) = limit.resets_at else {
        return "—".to_string();
    };
    let Some(reset) = timestamp_local(resets_at) else {
        return "—".to_string();
    };

    match is_hourly(limit) {
        true => format!("resets {}", reset.format("%H:%M")),
        false => format!(
            "resets {}{} {}",
            reset.day(),
            ordinal_suffix(reset.day()),
            reset.format("%H:%M"),
        ),
    }
}

fn ordinal_suffix(day: u32) -> &'static str {
    match day % 100 {
        11..=13 => "th",
        _ => match day % 10 {
            1 => "st",
            2 => "nd",
            3 => "rd",
            _ => "th",
        },
    }
}

fn timestamp_local(timestamp: u64) -> Option<DateTime<Local>> {
    let timestamp = i64::try_from(timestamp).ok()?;
    Utc.timestamp_opt(timestamp, 0).single().map(DateTime::from)
}

fn quota_bar(percent: u64) -> String {
    const SEGMENTS: usize = 6;
    let filled = ((percent.min(100) * SEGMENTS as u64 + 50) / 100) as usize;
    format!("{}{}", "▰".repeat(filled), "▱".repeat(SEGMENTS - filled))
}

/// Query the enabled providers, keeping failures alongside successes so one
/// missing CLI never hides the other's numbers. A provider the user switched
/// off is never contacted and never reported as an error.
pub fn fetch_enabled(providers: &config::ProviderConfig) -> (Vec<Usage>, Vec<String>) {
    fetch_providers(providers, |name| match name {
        "Codex" => codex::fetch(),
        "Claude" => claude::fetch(),
        "Cursor" => cursor::fetch(),
        _ => unreachable!(),
    })
}

fn fetch_providers(
    providers: &config::ProviderConfig,
    fetch: impl Fn(&'static str) -> Result<Vec<Limit>, String> + Sync,
) -> (Vec<Usage>, Vec<String>) {
    std::thread::scope(|scope| {
        // Start all independent requests before waiting. Join in display order
        // so a slow service cannot shuffle rows or add its timeout to the next.
        let mut pending = Vec::new();
        for (name, enabled) in [
            ("Codex", providers.codex),
            ("Claude", providers.claude),
            ("Cursor", providers.cursor),
        ] {
            if enabled {
                let fetch = &fetch;
                pending.push((name, scope.spawn(move || fetch(name))));
            }
        }

        let mut usages = Vec::new();
        let mut errors = Vec::new();
        for (name, reader) in pending {
            match reader.join() {
                Ok(Ok(limits)) => usages.push(Usage { name, limits }),
                Ok(Err(error)) => errors.push(format!("{name}: {error}")),
                Err(_) => errors.push(format!("{name}: quota reader failed")),
            }
        }
        (usages, errors)
    })
}

pub fn summary(usages: &[Usage]) -> String {
    let parts: Vec<String> = usages
        .iter()
        .filter_map(|usage| Some(format!("{} {}%", usage.name, usage.remaining_percent()?)))
        .collect();

    match parts.is_empty() {
        true => "Agent quota unavailable".to_string(),
        false => parts.join(", "),
    }
}

pub fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::{
        config::ProviderConfig, fetch_providers, meter_groups, ordinal_suffix, reset_label,
        summary, tray_summary, Limit, Usage,
    };
    use std::{sync::mpsc, sync::Mutex, time::Duration};

    #[test]
    fn enabled_readers_run_concurrently_and_keep_display_order() {
        let (tx, rx) = mpsc::channel();
        let rx = Mutex::new(rx);
        let providers = ProviderConfig {
            codex: true,
            claude: false,
            cursor: true,
        };
        let (usages, errors) = fetch_providers(&providers, |name| {
            match name {
                "Codex" => rx
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap(),
                "Cursor" => tx.send(()).unwrap(),
                _ => panic!("disabled provider was contacted"),
            }
            Ok(vec![])
        });
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(
            usages.iter().map(|u| u.name).collect::<Vec<_>>(),
            ["Codex", "Cursor"]
        );
    }

    #[test]
    fn failed_readers_leave_successful_results_available() {
        let (usages, errors) = fetch_providers(&ProviderConfig::default(), |name| {
            if name == "Claude" {
                Ok(vec![])
            } else {
                Err("offline".into())
            }
        });
        assert_eq!(usages.len(), 1);
        assert_eq!(usages[0].name, "Claude");
        assert_eq!(errors, ["Codex: offline", "Cursor: offline"]);
    }

    #[test]
    fn meters_keep_numbers_and_put_short_windows_first() {
        let limit = |label: &str, used: f64| Limit {
            label: label.into(),
            used_percent: used,
            resets_at: None,
        };
        let groups = meter_groups(&[Usage {
            name: "Codex",
            limits: vec![
                limit("Weekly", 82.0),
                limit("Spark 5-hour", 0.0),
                limit("5-hour", 10.0),
            ],
        }]);
        assert_eq!(groups[0].provider, "Codex");
        assert_eq!(groups[0].meters[0].label, "5-hour");
        assert_eq!(groups[0].meters[1].remaining_percent, 18);
        assert_eq!(groups[1].provider, "Codex Spark");
        assert_eq!(groups[1].meters[0].label, "5-hour");
    }

    #[test]
    fn exhausted_windows_stay_in_the_panel_and_leave_the_menu_bar() {
        let limit = |label: &str, used: f64| Limit {
            label: label.into(),
            used_percent: used,
            resets_at: None,
        };
        let usages = [Usage {
            name: "Claude",
            limits: vec![limit("5-hour", 100.0), limit("Weekly", 40.0)],
        }];
        assert_eq!(tray_summary(&usages), "");
        assert_eq!(summary(&usages), "Claude 0%");
        let groups = meter_groups(&usages);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].meters.len(), 2);
        assert_eq!(groups[0].meters[0].remaining_percent, 0);
        assert_eq!(groups[0].meters[1].label, "Weekly");
    }

    #[test]
    fn reset_labels_count_down_while_the_window_is_close() {
        assert_eq!(reset_label(None, 0), "");
        assert_eq!(reset_label(Some(30), 0), "in <1m");
        assert_eq!(reset_label(Some(42 * 60), 0), "in 42m");
        assert_eq!(reset_label(Some(2 * 3_600 + 5 * 60), 0), "in 2h 5m");
    }

    #[test]
    fn reset_display_handles_local_midnight_weekly_and_missing_data() {
        use chrono::{Local, TimeZone};
        let at = |day, hour, min| {
            Local
                .with_ymd_and_hms(2026, 12, day, hour, min, 0)
                .unwrap()
                .timestamp() as u64
        };
        let now = at(26, 23, 40);
        assert_eq!(
            super::reset_clock(Some(at(26, 23, 45)), now),
            "Today, 23:45"
        );
        assert_eq!(
            super::reset_clock(Some(at(27, 0, 5)), now),
            "Tomorrow, 00:05"
        );
        assert_eq!(
            super::reset_clock(Some(at(30, 19, 30)), now),
            "Wed, Dec 30 · 19:30"
        );
        assert_eq!(super::reset_clock(None, now), "Not reported");
        assert_eq!(super::reset_clock(Some(0), now), "Not reported");
        assert_eq!(reset_label(Some(u64::MAX), now), "");
        assert_eq!(reset_label(Some(now), now), "Reset due");
        assert_eq!(reset_label(Some(now + 172_800 + 3600), now), "in 2d 1h");
    }

    #[test]
    fn additional_windows_keep_their_reset_and_cannot_hide_the_main_quota() {
        let sample = Usage {
            name: "Codex",
            limits: [
                ("Other · Weekly", 98.0, Some(135)),
                ("Spark 5-hour", 100.0, Some(92)),
                ("Weekly", 16.0, Some(270)),
                ("Other · 5-hour", 2.0, Some(74)),
                ("Spend limit", 4.0, None),
            ]
            .map(|(label, used_percent, resets_at)| Limit {
                label: label.to_string(),
                used_percent,
                resets_at,
            })
            .to_vec(),
        };
        assert_eq!(sample.remaining_percent(), Some(84));
        let groups = meter_groups(&[sample]);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].provider, "Codex");
        assert_eq!(groups[1].provider, "Codex Other");
        assert_eq!(groups[2].provider, "Codex Spark");
        let windows = groups
            .iter()
            .flat_map(|group| &group.meters)
            .map(|m| (m.label.as_str(), m.resets_at))
            .collect::<Vec<_>>();
        assert_eq!(
            windows,
            [
                ("Weekly", Some(270)),
                ("Spend limit", None),
                ("5-hour", Some(74)),
                ("Weekly", Some(135)),
                ("5-hour", Some(92))
            ]
        );
    }

    #[test]
    fn claude_model_limits_are_visible_without_overriding_the_main_weekly_limit() {
        let limits = crate::claude::parse(
            br#"{
            "seven_day": {"utilization": 12, "resets_at": 1787830456},
            "seven_day_opus": {"utilization": 100, "resets_at": 1787830457}
        }"#,
        )
        .unwrap();
        let usages = [Usage {
            name: "Claude",
            limits,
        }];
        assert_eq!(tray_summary(&usages), "Claude 88%");
        assert_eq!(summary(&usages), "Claude 88%");
        assert_eq!(
            meter_groups(&usages)[0].meters[1].resets_at,
            Some(1787830457)
        );
    }

    #[test]
    fn formats_date_ordinals() {
        assert_eq!(ordinal_suffix(1), "st");
        assert_eq!(ordinal_suffix(2), "nd");
        assert_eq!(ordinal_suffix(3), "rd");
        assert_eq!(ordinal_suffix(11), "th");
        assert_eq!(ordinal_suffix(21), "st");
        assert_eq!(ordinal_suffix(27), "th");
    }
}
