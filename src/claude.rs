//! Claude quota, read from the endpoint behind Claude Code's `/usage` screen.
//!
//! This reuses the OAuth token Claude Code stored at sign-in. Nothing is ever
//! written back, and the token is handed to curl over stdin so it stays out of
//! the process table.

use crate::{reset::parse_reset, Limit};
use serde_json::Value;
use std::{
    env, fs,
    io::{self, Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const OAUTH_BETA: &str = "oauth-2025-04-20";
const KEYCHAIN_SERVICE: &str = "Claude Code-credentials";
const KEYCHAIN_TIMEOUT: Duration = Duration::from_secs(8);

pub fn fetch() -> Result<Vec<Limit>, String> {
    let token = access_token()?;
    parse(&request_usage(&token)?)
}

fn access_token() -> Result<String, String> {
    let raw = credentials()?;
    let parsed: Value = serde_json::from_str(&raw)
        .map_err(|error| format!("unable to parse Claude credentials: {error}"))?;
    let oauth = parsed
        .get("claudeAiOauth")
        .ok_or("Claude credentials hold no OAuth session; sign in with `claude` first")?;

    // Only Claude Code refreshes this token, so name the fix rather than
    // letting the request come back as an opaque 401.
    let expired = oauth
        .get("expiresAt")
        .and_then(Value::as_u64)
        .is_some_and(|expiry| expiry <= now_millis());
    if expired {
        return Err("Claude OAuth token expired; start `claude` once to refresh it".to_string());
    }

    match oauth.get("accessToken").and_then(Value::as_str) {
        Some(token) if !token.is_empty() => Ok(token.to_string()),
        _ => Err("Claude credentials hold no access token".to_string()),
    }
}

/// The token lives in the macOS keychain, or in a plain file elsewhere.
fn credentials() -> Result<String, String> {
    let account = env::var("USER").unwrap_or_default();
    let keychain = read_keychain(
        Command::new("/usr/bin/security")
            .args(["find-generic-password", "-a", &account, "-w", "-s"])
            .arg(KEYCHAIN_SERVICE),
        KEYCHAIN_TIMEOUT,
    );
    let error = match keychain {
        Ok(output) => return Ok(String::from_utf8_lossy(&output).trim().to_string()),
        Err(error) => error,
    };

    let path = config_dir().join(".credentials.json");
    fs::read_to_string(&path).map_err(|file_error| {
        if error.kind() == io::ErrorKind::TimedOut {
            return "Claude Keychain access timed out; check the Mac for a permission prompt"
                .into();
        }
        format!(
            "no keychain entry and {} is unreadable ({file_error}); sign in with `claude` first",
            path.display()
        )
    })
}

// A locked Keychain or an unanswered prompt can otherwise block every refresh.
fn read_keychain(command: &mut Command, timeout: Duration) -> io::Result<Vec<u8>> {
    let mut child = command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    thread::scope(|scope| {
        let reader = scope.spawn(move || {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes)?;
            Ok(bytes)
        });
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return reader.join().unwrap(),
                Ok(Some(_)) => return Err(io::ErrorKind::NotFound.into()),
                Ok(None) if start.elapsed() < timeout => thread::sleep(Duration::from_millis(20)),
                result => {
                    let _ = child.kill();
                    let _ = child.wait();
                    result?;
                    return Err(io::ErrorKind::TimedOut.into());
                }
            }
        }
    })
}

fn config_dir() -> PathBuf {
    env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env::var("HOME").unwrap_or_default()).join(".claude"))
}

fn request_usage(token: &str) -> Result<Vec<u8>, String> {
    let mut child = Command::new("/usr/bin/curl")
        .args(["--disable", "--silent", "--show-error", "--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("failed to launch curl: {error}"))?;

    // Curl config values are double-quoted, so escape what would end the quote.
    let config = format!(
        "url = \"{USAGE_URL}\"\n\
         header = \"Authorization: Bearer {}\"\n\
         header = \"anthropic-beta: {OAUTH_BETA}\"\n\
         user-agent = \"gauge/{}\"\n\
         max-time = 10\n\
         write-out = \"\\n%{{http_code}}\"\n",
        token.replace('\\', "\\\\").replace('"', "\\\""),
        env!("CARGO_PKG_VERSION"),
    );
    child
        .stdin
        .take()
        .ok_or("curl stdin unavailable")?
        .write_all(config.as_bytes())
        .map_err(|error| format!("failed writing curl config: {error}"))?;

    let output = child
        .wait_with_output()
        .map_err(|error| format!("failed waiting for curl: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "could not reach the usage endpoint: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }

    split_status(output.stdout)
}

/// `write-out` appends `\n<http_code>` after the body; peel it back off.
fn split_status(mut body: Vec<u8>) -> Result<Vec<u8>, String> {
    let separator = body
        .iter()
        .rposition(|byte| *byte == b'\n')
        .ok_or("usage endpoint sent an empty response")?;
    let status = String::from_utf8_lossy(&body[separator + 1..])
        .trim()
        .parse::<u16>()
        .map_err(|_| "usage endpoint sent no HTTP status")?;
    body.truncate(separator);

    match status {
        200 => Ok(body),
        401 | 403 => Err("Claude OAuth token rejected; start `claude` once to refresh it".into()),
        _ => Err(format!(
            "usage endpoint returned HTTP {status}: {}",
            String::from_utf8_lossy(&body).trim()
        )),
    }
}

/// Claude's usage endpoint can return a normalized limits list, keyed
/// utilization windows, or both. Both formats report percentages.
pub fn parse(body: &[u8]) -> Result<Vec<Limit>, String> {
    let payload: Value = serde_json::from_slice(body)
        .map_err(|error| format!("unable to parse Claude usage: {error}"))?;

    let mut limits = Vec::new();
    if let Some(entries) = payload["limits"].as_array() {
        for entry in entries {
            if let Some(kind) = entry["kind"].as_str() {
                add_window(&mut limits, kind, entry);
            }
        }
    }
    if let Some(entries) = payload.as_object() {
        for (kind, entry) in entries {
            if entry.get("utilization").is_some() {
                add_window(&mut limits, kind, entry);
            }
        }
    }
    limits.sort_by_key(|limit| match limit.label.as_str() {
        "5-hour" => 0,
        "Weekly" => 1,
        "Extra usage" => 3,
        _ => 2,
    });

    match limits.is_empty() {
        true => Err("Claude reported no usage windows (subscription plans only)".to_string()),
        false => Ok(limits),
    }
}

fn add_window(limits: &mut Vec<Limit>, kind: &str, entry: &Value) {
    if kind.is_empty()
        || entry["is_enabled"] == false
        || (kind == "extra_usage" && entry.get("monthly_limit").is_some_and(Value::is_null))
    {
        return;
    }
    let Some(used_percent) = entry["percent"]
        .as_f64()
        .or_else(|| entry["utilization"].as_f64())
    else {
        return;
    };
    let label = label(kind);
    let resets_at = ["resetsAt", "resets_at", "resetAt", "reset_at"]
        .iter()
        .find_map(|key| entry.get(key).and_then(parse_reset));
    if let Some(existing) = limits.iter_mut().find(|limit| {
        limit.label == label
            && (limit.resets_at.is_none() || resets_at.is_none() || limit.resets_at == resets_at)
    }) {
        existing.resets_at = existing.resets_at.or(resets_at);
    } else {
        limits.push(Limit {
            label,
            used_percent,
            resets_at,
        });
    }
}

fn label(kind: &str) -> String {
    match kind {
        "session" | "five_hour" => "5-hour".to_string(),
        "weekly_all" | "seven_day" => "Weekly".to_string(),
        "weekly_oauth_apps" | "seven_day_oauth_apps" => "Weekly (OAuth apps)".to_string(),
        "extra_usage" => "Extra usage".into(),
        other => {
            if let Some(name) = other
                .strip_prefix("seven_day_")
                .or_else(|| other.strip_prefix("weekly_"))
            {
                let mut name = name.replace('_', " ");
                if let Some(first) = name.get_mut(..1) {
                    first.make_ascii_uppercase();
                }
                format!("Weekly ({name})")
            } else {
                other.replace('_', " ")
            }
        }
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn keychain_reader_returns_output_and_reaps_an_unanswered_prompt() {
        let output = read_keychain(
            Command::new("/bin/echo").arg("dummy"),
            Duration::from_secs(2),
        );
        assert_eq!(output.unwrap(), b"dummy\n");
        let stalled = read_keychain(
            Command::new("/bin/sleep").arg("5"),
            Duration::from_millis(50),
        );
        assert_eq!(stalled.unwrap_err().kind(), io::ErrorKind::TimedOut);
    }
}
