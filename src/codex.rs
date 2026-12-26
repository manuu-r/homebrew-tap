//! Codex quota, read over the `codex app-server` JSON-RPC protocol.

use crate::{reset::parse_reset, Limit};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    env,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{ChildStdin, Command, Stdio},
    sync::mpsc::Receiver,
    thread,
    time::{Duration, Instant},
};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// The rate-limit read goes out to the backend, so allow for a round trip.
const READ_TIMEOUT: Duration = Duration::from_secs(15);

pub fn fetch() -> Result<Vec<Limit>, String> {
    let executable = find_executable().ok_or("codex CLI not found; install and sign in first")?;

    let mut child = Command::new(executable)
        .args(["app-server", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("failed to launch codex: {error}"))?;

    let stdout = child.stdout.take().ok_or("codex stdout unavailable")?;
    let (sender, receiver) = std::sync::mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });

    let result = child
        .stdin
        .take()
        .ok_or_else(|| "codex stdin unavailable".to_string())
        .and_then(|stdin| request_limits(stdin, &receiver));

    let _ = child.kill();
    let _ = child.wait();
    result
}

fn request_limits(
    mut stdin: ChildStdin,
    receiver: &Receiver<String>,
) -> Result<Vec<Limit>, String> {
    // The app-server serves nothing until `initialize` is answered and
    // acknowledged with an `initialized` notification.
    send(
        &mut stdin,
        &format!(
            r#"{{"id":1,"method":"initialize","params":{{"clientInfo":{{"name":"gauge","version":"{}"}}}}}}"#,
            env!("CARGO_PKG_VERSION")
        ),
    )?;
    await_response(receiver, 1, HANDSHAKE_TIMEOUT)?;

    send(&mut stdin, r#"{"method":"initialized"}"#)?;
    send(
        &mut stdin,
        r#"{"id":2,"method":"account/rateLimits/read","params":{}}"#,
    )?;

    // Hold stdin open: closing it shuts the app-server down mid-answer.
    let response = await_response(receiver, 2, READ_TIMEOUT)?;
    parse(&response)
}

fn send(stdin: &mut ChildStdin, payload: &str) -> Result<(), String> {
    writeln!(stdin, "{payload}").map_err(|error| format!("failed writing to codex: {error}"))
}

fn await_response(
    receiver: &Receiver<String>,
    id: u64,
    timeout: Duration,
) -> Result<Value, String> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or("codex did not answer in time")?;
        let line = receiver
            .recv_timeout(remaining)
            .map_err(|_| "codex did not answer in time")?;

        match serde_json::from_str::<Value>(&line) {
            Ok(value) if value.get("id").and_then(Value::as_u64) == Some(id) => return Ok(value),
            _ => continue,
        }
    }
}

pub fn parse(response: &Value) -> Result<Vec<Limit>, String> {
    if let Some(error) = response.get("error") {
        return Err(format!("rate-limit request failed: {error}"));
    }
    let result = response.get("result").ok_or("codex sent no result")?;

    // The historical flat view normally mirrors a keyed snapshot. Give the
    // keyed readings priority, filling in any missing windows or reset times.
    let flat = &result["rateLimits"];
    let mut buckets = BTreeMap::new();
    if let Some(map) = result["rateLimitsByLimitId"].as_object() {
        for (key, bucket) in map {
            if bucket.is_object() {
                buckets.insert(text(bucket, "limitId").unwrap_or(key), bucket);
            }
        }
    }
    let flat_id = text(flat, "limitId")
        .or_else(|| buckets.contains_key("codex").then_some("codex"))
        .or_else(|| {
            buckets.iter().find_map(|(&id, &bucket)| {
                // Older flat snapshots can omit the model identifiers.
                let same_windows = ["primary", "secondary"]
                    .iter()
                    .all(|key| flat[key] == bucket[key]);
                let metered = flat["primary"].is_object() || flat["secondary"].is_object();
                (bucket == flat || (metered && same_windows)).then_some(id)
            })
        })
        .unwrap_or("codex");
    if flat.is_object() {
        buckets.entry(flat_id).or_insert(flat);
    }
    let mut buckets: Vec<_> = buckets.into_iter().collect();
    buckets.sort_by_key(|&(id, _)| id != "codex");
    let names: Vec<_> = buckets
        .iter()
        .map(|&(id, bucket)| bucket_name(id, bucket))
        .collect();
    let mut limits = Vec::new();
    let mut caps: Vec<(Value, usize)> = Vec::new();
    for (&(id, bucket), name) in buckets.iter().zip(&names) {
        let prefix = if id == "codex" {
            String::new()
        } else if names.iter().filter(|&n| n == name).count() > 1 {
            format!("{name} ({id}) · ")
        } else if name == "Spark" {
            "Spark ".to_string()
        } else {
            format!("{name} · ")
        };
        let mirror = if id == flat_id { flat } else { &Value::Null };
        for key in ["primary", "secondary"] {
            if let Some(limit) = window(&bucket[key], &mirror[key], &prefix) {
                limits.push(limit);
            }
        }
        // Display an account-wide spend control only once if it is repeated.
        let fallback = &mirror["individualLimit"];
        let cap = bucket
            .get("individualLimit")
            .filter(|v| v["remainingPercent"].is_number())
            .unwrap_or(fallback);
        if let Some(remaining) = cap["remainingPercent"].as_f64() {
            let resets_at =
                parse_reset(&cap["resetsAt"]).or_else(|| parse_reset(&fallback["resetsAt"]));
            let mut identity = cap.clone();
            if let Some(fields) = identity.as_object_mut() {
                fields.remove("resetsAt");
            }
            // A sparse copy of the same cap may supply the missing reset,
            // but distinct reported reset times belong to separate periods.
            if let Some((_, index)) = caps.iter().find(|(seen, index)| {
                let previous = limits[*index].resets_at;
                *seen == identity
                    && (previous.is_none() || resets_at.is_none() || previous == resets_at)
            }) {
                let existing = &mut limits[*index];
                existing.resets_at = existing.resets_at.or(resets_at);
                continue;
            }
            caps.push((identity, limits.len()));
            limits.push(Limit {
                label: format!("{prefix}Spend limit"),
                used_percent: 100.0 - remaining,
                resets_at,
            });
        }
    }

    match limits.is_empty() {
        true => Err("codex reported no usage windows".to_string()),
        false => Ok(limits),
    }
}

fn window(keyed: &Value, mirror: &Value, prefix: &str) -> Option<Limit> {
    let value = if keyed["usedPercent"].is_number() {
        keyed
    } else {
        mirror
    };
    let mirror_duration = mirror["windowDurationMins"].as_u64();
    let duration = value["windowDurationMins"].as_u64().or(mirror_duration);
    let mut resets_at = parse_reset(&value["resetsAt"]);
    if resets_at.is_none() && (mirror_duration.is_none() || duration == mirror_duration) {
        resets_at = parse_reset(&mirror["resetsAt"]);
    }
    Some(Limit {
        label: format!("{prefix}{}", label(duration)),
        used_percent: value["usedPercent"].as_f64()?,
        resets_at,
    })
}

fn text<'a>(bucket: &'a Value, key: &str) -> Option<&'a str> {
    bucket
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn bucket_name(id: &str, bucket: &Value) -> String {
    let name = text(bucket, "limitName").or_else(|| text(bucket, "normalModelSlug"));
    if name.unwrap_or(id).to_ascii_lowercase().contains("spark") {
        return "Spark".into();
    }
    if let Some(name) = name {
        return name.to_owned();
    }
    let mut label = id.strip_prefix("codex_").unwrap_or(id).replace('_', " ");
    if let Some(first) = label.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    label
}

fn label(minutes: Option<u64>) -> String {
    match minutes {
        Some(1_440) => "Daily".to_string(),
        Some(10_080) => "Weekly".to_string(),
        Some(0) | None => "Usage window".to_string(),
        Some(minutes) if minutes % 60 == 0 => format!("{}-hour", minutes / 60),
        Some(minutes) => format!("{minutes}-minute"),
    }
}

fn find_executable() -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .chain(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from))
        .map(|directory| directory.join("codex"))
        .find(|candidate| candidate.is_file())
}
