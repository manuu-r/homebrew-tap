use gauge::{claude, codex, cursor, Usage};
use serde_json::json;

fn usage(limits: Vec<gauge::Limit>) -> Usage {
    Usage {
        name: "Test",
        limits,
    }
}

#[test]
fn codex_reports_remaining_quota() {
    let response = json!({"id": 2, "result": {"rateLimits": {
        "primary": {"usedPercent": 19, "windowDurationMins": 10080, "resetsAt": 1787830457},
        "secondary": null,
    }}});
    let limits = codex::parse(&response).unwrap();

    assert_eq!(limits.len(), 1);
    assert_eq!(limits[0].label, "Weekly");
    assert_eq!(limits[0].resets_at, Some(1_787_830_457));
    assert_eq!(usage(limits).remaining_percent(), Some(81));
}

#[test]
fn codex_prefers_the_codex_bucket_of_multi_limit_accounts() {
    let response = json!({"id": 2, "result": {
        "rateLimits": {"primary": {"usedPercent": 5}},
        "rateLimitsByLimitId": {
            "codex_other": {"primary": {"usedPercent": 99, "resetsAt": 1787830457}},
            "codex": {"primary": {"usedPercent": 80}},
            "codex_bengalfox": {
                "limitName": "GPT-5.3-Codex-Spark",
                "primary": {"usedPercent": 95, "windowDurationMins": 10080}
            },
        },
    }});
    let limits = codex::parse(&response).unwrap();

    // No window length, and the flat view must not win over the keyed one.
    assert_eq!(limits[0].label, "Usage window");
    assert_eq!(limits[1].label, "Spark Weekly");
    assert_eq!(limits.len(), 3);
    assert_eq!(limits[2].label, "Other · Usage window");
    assert_eq!(limits[2].resets_at, Some(1_787_830_457));
    // Extra models do not replace the regular Codex quota in the headline.
    let account = Usage {
        name: "Codex",
        limits,
    };
    assert_eq!(account.remaining_percent(), Some(20));
    assert_eq!(gauge::tray_summary(&[account]), "Codex 20%");
}

#[test]
fn codex_deduplicates_mirrors_and_preserves_all_window_and_spend_resets() {
    let cap = json!({"limit":"50", "used":"20", "remainingPercent":60, "resetsAt":1787830457});
    let response = json!({"result":{
        "rateLimits": {
            "limitId": "codex",
            "primary":{"usedPercent":5, "windowDurationMins":300, "resetsAt":"1787830450000"},
            "secondary":{"usedPercent":15, "windowDurationMins":10080, "resetsAt":1787830451}
        },
        "rateLimitsByLimitId":{
            "codex": {
                "primary":{"usedPercent":12, "resetsAt":null},
                "individualLimit":cap
            },
            "model_a":{
                "limitName":"Review",
                "primary":{"usedPercent":90, "windowDurationMins":30, "resetsAt":1787830452},
                "individualLimit":cap
            },
            "model_b":{
                "limitName":"Review",
                "primary":{"usedPercent":90, "windowDurationMins":30, "resetsAt":1787830453}
            }
        }
    }});
    let limits = codex::parse(&response).unwrap();
    assert_eq!(limits.len(), 5);
    assert_eq!(limits[0].label, "5-hour");
    assert_eq!(limits[0].used_percent, 12.0);
    assert_eq!(limits[0].resets_at, Some(1_787_830_450));
    assert_eq!(limits[1].label, "Weekly");
    assert_eq!(limits[1].resets_at, Some(1_787_830_451));
    assert_eq!(limits[2].label, "Spend limit");
    assert_eq!(limits[2].remaining_percent(), 60);
    assert_eq!(limits[2].resets_at, Some(1_787_830_457));
    assert_eq!(limits[3].label, "Review (model_a) · 30-minute");
    assert_eq!(limits[3].resets_at, Some(1_787_830_452));
    assert_eq!(limits[4].label, "Review (model_b) · 30-minute");
    assert_eq!(limits[4].resets_at, Some(1_787_830_453));
}

#[test]
fn codex_merges_sparse_spend_caps_without_losing_resets_or_keyed_usage() {
    let cap = json!({"limit":"50", "used":"20", "remainingPercent":60});
    let mut dated = cap.clone();
    dated["resetsAt"] = json!(1787830457);
    for (main, other) in [(&cap, &dated), (&dated, &cap)] {
        let response = json!({"result":{"rateLimitsByLimitId":{
            "codex":{"individualLimit":main},
            "model_a":{"individualLimit":other}
        }}});
        let limits = codex::parse(&response).unwrap();
        assert_eq!(limits.len(), 1);
        assert_eq!(limits[0].label, "Spend limit");
        assert_eq!(limits[0].resets_at, Some(1_787_830_457));
    }

    dated["remainingPercent"] = json!(70);
    let response = json!({"result":{
        "rateLimits":{"individualLimit":dated},
        "rateLimitsByLimitId":{
            "codex":{"individualLimit":cap},
            "model_a":{"individualLimit":cap},
            "model_b":{"individualLimit":{"limit":"50","used":"20","remainingPercent":60,"resetsAt":1787830458}}
        }
    }});
    let limits = codex::parse(&response).unwrap();
    assert_eq!(limits.len(), 2);
    assert_eq!(limits[0].remaining_percent(), 60);
    assert_eq!(limits[0].resets_at, Some(1_787_830_457));
    assert_eq!(limits[1].resets_at, Some(1_787_830_458));
}

#[test]
fn invalid_reset_values_do_not_hide_percentages_or_block_valid_fallbacks() {
    for invalid in [
        json!(0),
        json!(-1),
        json!(u64::MAX),
        json!("18446744073709551615"),
        json!({"seconds": 1_787_830_457_000_u64}),
        json!("invalid"),
    ] {
        let response = json!({"result":{
            "rateLimits":{"individualLimit":{"remainingPercent":35,"resetsAt":1787830457}},
            "rateLimitsByLimitId":{"codex":{
                "primary":{"usedPercent":12,"resetsAt":invalid},
                "individualLimit":{"remainingPercent":34,"resetsAt":invalid}
            }}
        }});
        let limits = codex::parse(&response).unwrap();
        assert_eq!(limits[0].remaining_percent(), 88);
        assert_eq!(limits[0].resets_at, None, "{invalid:?}");
        assert_eq!(limits[1].remaining_percent(), 34);
        assert_eq!(limits[1].resets_at, Some(1_787_830_457));
    }
}

#[test]
fn codex_does_not_repeat_a_model_exposed_in_both_views() {
    let model = json!({"limitId":"model", "limitName":"Review",
        "primary":{"usedPercent":50,"windowDurationMins":1440,"resetsAt":1787830452}});
    for flat in [model.clone(), json!({"primary":model["primary"]})] {
        let response = json!({"result":{
            "rateLimits": flat,
            "rateLimitsByLimitId": { "model": model }
        }});
        let limits = codex::parse(&response).unwrap();
        assert_eq!(limits.len(), 1);
        assert_eq!(limits[0].label, "Review · Daily");
        assert_eq!(limits[0].resets_at, Some(1_787_830_452));
    }
}

#[test]
fn codex_surfaces_protocol_errors() {
    let response = json!({"id": 2, "error": {"message": "not signed in"}});
    assert!(codex::parse(&response).is_err());
    assert!(codex::parse(&json!({"id": 2, "result": {}})).is_err());
}

#[test]
fn claude_reads_every_metered_window() {
    let body = br#"{"limits": [
        {"kind": "session", "percent": 34, "resets_at": "2026-08-22T15:45:00Z"},
        {"kind": "weekly_all", "percent": 35, "resets_at": 1787830457000},
        {"kind": "weekly_opus", "percent": 4}
    ]}"#;
    let limits = claude::parse(body).unwrap();

    assert_eq!(limits.len(), 3);
    assert_eq!(limits[0].label, "5-hour");
    assert_eq!(limits[0].resets_at, Some(1_787_413_500));
    assert_eq!(limits[1].resets_at, Some(1_787_830_457));
    assert_eq!(limits[2].label, "Weekly (Opus)");

    // The headline follows the tightest window, not the largest remainder.
    assert_eq!(usage(limits).remaining_percent(), Some(65));
}

#[test]
fn claude_rejects_a_payload_without_windows() {
    assert!(claude::parse(br#"{"limits": []}"#).is_err());
    assert!(claude::parse(b"not json").is_err());
}

#[test]
fn claude_keyed_usage_includes_model_resets_and_only_metered_extra_usage() {
    let body = br#"{
        "five_hour":{"utilization":0.5, "resets_at":"2026-08-22T17:45:00+02:00"},
        "seven_day":{"utilization":99, "resets_at":"1787830457000"},
        "seven_day_sonnet":{"utilization":34, "resets_at":1787830458},
        "seven_day_opus":null,
        "extra_usage":{"is_enabled":true, "monthly_limit":100, "utilization":20, "resets_at":1787830460}
    }"#;
    let limits = claude::parse(body).unwrap();
    assert_eq!(limits.len(), 4);
    assert_eq!(limits[0].label, "5-hour");
    assert_eq!(limits[0].used_percent, 0.5);
    assert_eq!(limits[0].resets_at, Some(1_787_413_500));
    assert_eq!(limits[1].label, "Weekly");
    assert_eq!(limits[1].resets_at, Some(1_787_830_457));
    assert_eq!(limits[2].label, "Weekly (Sonnet)");
    assert_eq!(limits[2].resets_at, Some(1_787_830_458));
    assert_eq!(limits[3].label, "Extra usage");
    assert_eq!(limits[3].resets_at, Some(1_787_830_460));
    let extra =
        claude::parse(br#"{"seven_day_oauth_apps":{"utilization":1,"resets_at":1787830460}}"#)
            .unwrap();
    assert_eq!(extra[0].label, "Weekly (OAuth apps)");
    assert!(claude::parse(br#"{"extra_usage":{"monthly_limit":null, "utilization":0}}"#).is_err());
}

#[test]
fn claude_merges_aliases_without_collapsing_separate_resets() {
    let body = br#"{
        "limits":[
            {"kind":"session","percent":30},
            {"kind":"weekly_opus","percent":10,"resetsAt":1787830457},
            {"kind":"weekly_opus","percent":40,"reset_at":1787830458}
        ],
        "five_hour":{"utilization":30,"resets_at":1787830456},
        "seven_day_opus":{"utilization":40,"resets_at":1787830458},
        "extra_usage":{"is_enabled":false,"utilization":0}
    }"#;
    let limits = claude::parse(body).unwrap();
    assert_eq!(limits.len(), 3);
    assert_eq!(limits[0].resets_at, Some(1_787_830_456));
    assert_eq!(limits[1].resets_at, Some(1_787_830_457));
    assert_eq!(limits[2].resets_at, Some(1_787_830_458));
}

#[test]
fn cursor_reports_supplied_billing_resets_without_inventing_a_date() {
    let body = br#"{"billingCycleEnd":"2026-08-22T15:45:00Z", "planUsage":{"limit":200}}"#;
    assert_eq!(
        cursor::parse_period(body).unwrap()[0].resets_at,
        Some(1_787_413_500)
    );
    let body = br#"{"planUsage":{"limit":"200", "billingCycleEnd":{"seconds":"1787830457"}}}"#;
    assert_eq!(
        cursor::parse_period(body).unwrap()[0].resets_at,
        Some(1_787_830_457)
    );
    let body = br#"{"billingCycleEnd":0,"planUsage":{"limit":200}}"#;
    assert_eq!(cursor::parse_period(body).unwrap()[0].resets_at, None);
}

#[test]
fn summary_notes_when_nothing_could_be_read() {
    assert_eq!(gauge::summary(&[]), "Agent quota unavailable");
}

#[test]
fn tray_is_compact_but_expanded_lines_show_every_window() {
    let usages = [
        Usage {
            name: "Codex",
            limits: vec![
                gauge::Limit {
                    label: "Weekly".into(),
                    used_percent: 80.0,
                    resets_at: None,
                },
                gauge::Limit {
                    label: "Spark Weekly".into(),
                    used_percent: 95.0,
                    resets_at: None,
                },
            ],
        },
        Usage {
            name: "Claude",
            limits: vec![
                gauge::Limit {
                    label: "5-hour".into(),
                    used_percent: 10.0,
                    resets_at: None,
                },
                gauge::Limit {
                    label: "Weekly".into(),
                    used_percent: 90.0,
                    resets_at: None,
                },
            ],
        },
    ];

    assert_eq!(gauge::tray_summary(&usages), "Codex 20%, Claude 90%");
    assert_eq!(
        gauge::quota_groups(&usages),
        [
            gauge::QuotaGroup {
                provider: "Codex",
                hourly_rows: vec![],
                weekly_rows: vec!["  Weekly  ▰▱▱▱▱▱  20%   (—)".to_string()],
            },
            gauge::QuotaGroup {
                provider: "Codex Spark",
                hourly_rows: vec![],
                weekly_rows: vec!["  Weekly  ▱▱▱▱▱▱  5%    (—)".to_string()],
            },
            gauge::QuotaGroup {
                provider: "Claude",
                hourly_rows: vec!["  Hourly  ▰▰▰▰▰▱  90%   (—)".to_string()],
                weekly_rows: vec!["  Weekly  ▰▱▱▱▱▱  10%   (—)".to_string()],
            },
        ]
    );
}
