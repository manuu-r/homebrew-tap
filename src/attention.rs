//! Agent attention events. Recording or dismissing a notice never authorizes a tool.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub const HOOK_SETUP_MESSAGE: &str = "Gauge hooks installed for Codex and Claude Code.\n\n\
    Codex still needs your approval:\n\
    1. Open Terminal and start a new Codex session with: codex\n\
    2. At the Codex prompt, type /hooks and press Return (not at the shell prompt).\n\
    3. Review the entries that run your Gauge executable with --hook codex. \
    Use the hook browser's trust action for each Gauge entry you approve. \
    Do not approve unrelated hooks just for Gauge.\n\
    4. Check /hooks again: Gauge entries should no longer need review. \
    Codex skips them until you trust them. Changed hooks may need approval again.\n\n\
    Claude Code: restart your sessions to load the installed hooks.\n\n\
    Keep Gauge running. Display hooks only show requests. With tray approvals enabled, \
    a PermissionRequest hook with --tray-approval also lets you approve a specific request. \
    Existing settings are preserved and backed up.";

const REQUEST_TTL_SECONDS: u64 = 60 * 60;
// Give a concurrently published request time to arrive before pruning its completion.
const COMPLETION_GRACE_SECONDS: u64 = 30;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub provider: String,
    pub session: String,
    pub project: String,
    pub message: String,
    pub kind: String,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requires_agent: bool,
}
#[derive(Serialize, Deserialize)]
struct Event {
    at: u128,
    provider: String,
    session: String,
    key: String,
    #[serde(default)]
    tool_use_id: Option<String>,
    #[serde(default)]
    turn_id: Option<String>,
    clear_session: bool,
    request: Option<Request>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dismissed_kind: Option<String>,
}
#[derive(Clone, Default, Serialize)]
pub struct Attention {
    pub requests: Vec<Request>,
    pub errors: Vec<String>,
}
pub fn directory() -> Result<PathBuf, String> {
    Ok(crate::config::path()?.with_file_name("attention"))
}
fn clean(value: &str, max: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect()
}
fn identity(v: &Value) -> String {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    // PermissionRequest can omit tool_use_id. Its human-readable justification
    // and sandbox flags are usually absent from PostToolUse, too.
    let input = &v["tool_input"];
    let canonical = match v["tool_name"].as_str() {
        Some("Bash" | "apply_patch") if input["command"].is_string() => {
            json!({"command":input["command"]})
        }
        Some("AskUserQuestion") if input["questions"].is_array() => {
            json!({"questions":input["questions"]})
        }
        _ => input.clone(),
    };
    canonical.to_string().hash(&mut hash);
    format!(
        "{}:{:016x}",
        v["tool_name"].as_str().unwrap_or("notification"),
        hash.finish()
    )
}

fn event(provider: &str, v: &Value) -> Option<Event> {
    let session = v["session_id"].as_str()?.to_string();
    if session.is_empty() {
        return None;
    }
    let name = v["hook_event_name"].as_str()?;
    let tool = v["tool_name"].as_str().unwrap_or("");
    let question =
        tool.contains("request_user_input") || tool == "AskUserQuestion" || tool == "ExitPlanMode";
    let notification = v["notification_type"].as_str().unwrap_or("");
    let waiting = name == "PermissionRequest"
        || name == "Elicitation"
        || (name == "PreToolUse" && question)
        || (name == "Notification"
            && matches!(
                notification,
                "permission_prompt" | "idle_prompt" | "elicitation_dialog"
            ));
    let clear_session = matches!(
        name,
        "UserPromptSubmit" | "SessionStart" | "SessionEnd" | "Stop" | "Interrupt" | "StopFailure"
    );
    let clear_tool = matches!(
        name,
        "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" | "ElicitationResult"
    );
    if !waiting && !clear_session && !clear_tool {
        return None;
    }
    // A successful async submission acknowledges delivery, not an answer.
    if name == "PostToolUse"
        && tool.contains("request_user_input_async")
        && v["tool_response"]["accepted"] != false
        && v["tool_response"]["answers"].is_null()
    {
        return None;
    }
    let key = identity(v);
    let project = v["cwd"].as_str().unwrap_or("");
    let message = v["tool_input"]["questions"]
        .as_array()
        .map(|qs| {
            qs.iter()
                .filter_map(|q| q["question"].as_str().or(q["title"].as_str()))
                .collect::<Vec<_>>()
                .join(" · ")
        })
        .filter(|s| !s.is_empty())
        .or_else(|| v["message"].as_str().map(str::to_string))
        .or_else(|| v["tool_input"]["description"].as_str().map(str::to_string))
        .or_else(|| v["tool_input"]["command"].as_str().map(str::to_string))
        .unwrap_or_else(|| format!("{tool} needs your response"));
    Some(Event {
        at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_nanos(),
        provider: provider.into(),
        session: session.clone(),
        key,
        tool_use_id: v["tool_use_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        turn_id: if matches!(name, "UserPromptSubmit" | "SessionStart" | "SessionEnd") {
            None
        } else {
            v["turn_id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        },
        clear_session,
        dismissed_kind: None,
        request: waiting.then(|| Request {
            id: String::new(), // Assigned the unique event file stem at publication.
            provider: provider.into(),
            session,
            project: clean(project, 300),
            message: clean(&message, 1200),
            kind: if name == "PermissionRequest" || notification == "permission_prompt" {
                "Approval"
            } else {
                "Input"
            }
            .into(),
            created_at: crate::now_seconds(),
            requires_agent: false,
        }),
    })
}
pub fn receive(provider: &str) -> Result<(), String> {
    record(provider, &read_input()?).map(|_| ())
}

pub fn read_input() -> Result<Value, String> {
    let mut input = String::new();
    std::io::stdin()
        .take(1_048_577)
        .read_to_string(&mut input)
        .map_err(|e| e.to_string())?;
    if input.len() > 1_048_576 {
        return Err("hook payload exceeds 1 MiB".into());
    }
    serde_json::from_str(&input).map_err(|e| e.to_string())
}

pub fn record(provider: &str, v: &Value) -> Result<Option<Request>, String> {
    if !matches!(provider, "Codex" | "Claude") {
        return Err("unknown hook provider".into());
    }
    match event(provider, v) {
        Some(event) => save(&directory()?, event),
        None => Ok(None),
    }
}

fn save(dir: &Path, mut event: Event) -> Result<Option<Request>, String> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| e.to_string())?;
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|e| e.to_string())?;
    let id = random
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let stem = format!("{}-{id}", event.at);
    let path = dir.join(format!("{stem}.tmp"));
    if let Some(request) = &mut event.request {
        request.id = stem;
    }
    private_write(
        &path,
        &serde_json::to_vec(&event).map_err(|e| e.to_string())?,
    )?;
    fs::rename(&path, path.with_extension("json")).map_err(|e| e.to_string())?;
    Ok(event.request)
}

/// Dismiss this exact instance, even if the same command was requested again.
pub fn dismiss(request: &Request) -> Result<(), String> {
    dismiss_in(&directory()?, request)
}

fn dismiss_in(dir: &Path, request: &Request) -> Result<(), String> {
    let valid = request.id.split_once('-').is_some_and(|(at, nonce)| {
        at.parse::<u128>().is_ok()
            && nonce.len() == 32
            && nonce.bytes().all(|b| b.is_ascii_hexdigit())
    });
    if !valid {
        return Err("invalid attention request id".into());
    }
    let _lock = collector_lock(dir).map_err(|error| error.to_string())?;
    let path = dir.join(format!("{}.json", request.id));
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    let mut event: Event = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
    let Some(hidden) = event.request.take() else {
        return Ok(());
    };
    // Drop the message and project immediately. Keep just the matching metadata
    // so this tool's eventual completion cannot hide another identical request.
    event.dismissed_kind = Some(hidden.kind);
    replace_event(&path, &event)
}

fn replace_event(path: &Path, event: &Event) -> Result<(), String> {
    let nonce = getrandom::u64().map_err(|e| e.to_string())?;
    let temp = path.with_extension(format!("{nonce:x}.tmp"));
    private_write(
        &temp,
        &serde_json::to_vec(event).map_err(|e| e.to_string())?,
    )?;
    fs::rename(temp, path).map_err(|e| e.to_string())
}

fn remove_event(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}
pub fn collect(enabled: &crate::config::ProviderConfig) -> Attention {
    match directory() {
        Ok(dir) => read(&dir, enabled, crate::now_seconds()),
        Err(e) => Attention {
            errors: vec![e],
            ..Default::default()
        },
    }
}
// A monitor, the CLI and an approval handler can collect simultaneously. Keep
// the snapshot and its compaction together, so a second reader cannot see a
// completion after the corresponding request was removed and consume another.
// Writers publish atomically by rename and never wait for a scan.
fn collector_lock(dir: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(dir.join(".collector.lock"))?;
    file.lock()?;
    Ok(file)
}

fn read(dir: &Path, enabled: &crate::config::ProviderConfig, now: u64) -> Attention {
    let mut result = Attention::default();
    let _lock = match collector_lock(dir) {
        Ok(lock) => lock,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return result,
        Err(e) => {
            result.errors.push(e.to_string());
            return result;
        }
    };
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return result,
        Err(e) => {
            result.errors.push(e.to_string());
            return result;
        }
    };
    let mut events = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                result.errors.push(e.to_string());
                continue;
            }
        };
        let path = entry.path();
        if path.extension().is_none_or(|s| s != "json") {
            continue;
        }
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                result.errors.push(e.to_string());
                continue;
            }
        };
        match serde_json::from_slice::<Event>(&bytes) {
            Ok(mut e) => {
                if let Some(r) = &mut e.request {
                    // Also upgrade the display IDs of pre-existing event files.
                    r.id = path.file_stem().unwrap().to_string_lossy().into_owned();
                }
                events.push((e, path));
            }
            Err(e) => result.errors.push(e.to_string()),
        }
    }
    events.sort_by_key(|(e, _)| e.at);
    // Only unresolved requests need to be replayed. A busy agent can otherwise
    // leave thousands of completed tool events for every badge refresh.
    let mut pending: Vec<(Event, PathBuf)> = Vec::new();
    let mut cleanup_errors = Vec::new();
    let mut discard = |path: &Path| {
        if let Err(error) = remove_event(path) {
            cleanup_errors.push(error);
        }
    };
    for (event, path) in events {
        let age = now.saturating_sub((event.at / 1_000_000_000) as u64);
        if age >= REQUEST_TTL_SECONDS {
            discard(&path);
            continue;
        }
        if event.clear_session {
            pending.retain(|(other, file)| {
                let done = event.same_scope(other);
                if done {
                    discard(file);
                }
                !done
            });
        } else {
            let matched = event.matching_request(&pending);
            if let Some(index) = matched {
                let (matched, file) = pending.remove(index);
                if event.pending_kind().is_none() {
                    if !event.same_call(&matched) {
                        // A completion lacking a shared call ID may belong to
                        // any of several identical commands. Never let a stale
                        // click authorize the remaining one after compaction.
                        for (candidate, path) in &mut pending {
                            if event.fallback_match(candidate) {
                                if let Some(request) = &mut candidate.request {
                                    request.requires_agent = true;
                                    if let Err(error) = replace_event(path, candidate) {
                                        result.errors.push(error);
                                        discard(path);
                                    }
                                }
                            }
                        }
                    }
                    // A completion must only consume one pending tool call.
                    discard(&file);
                    discard(&path);
                    continue;
                }
                discard(&file);
            }
            if event.pending_kind().is_some() {
                pending.push((event, path));
                continue;
            }
        }
        if age >= COMPLETION_GRACE_SECONDS {
            discard(&path);
        }
    }
    result.errors.extend(cleanup_errors);
    // Filtering after cleanup lets events resolve while a provider is hidden.
    result.requests = pending
        .into_iter()
        .rev()
        .filter_map(|(event, _)| match event.provider.as_str() {
            "Codex" if enabled.codex => event.request,
            "Claude" if enabled.claude => event.request,
            _ => None,
        })
        .collect();
    result
}

impl Event {
    fn pending_kind(&self) -> Option<&str> {
        self.request
            .as_ref()
            .map(|r| r.kind.as_str())
            .or(self.dismissed_kind.as_deref())
    }

    fn same_scope(&self, other: &Self) -> bool {
        self.provider == other.provider
            && self.session == other.session
            && (self.turn_id.is_none() || other.turn_id.is_none() || self.turn_id == other.turn_id)
    }

    fn same_call(&self, other: &Self) -> bool {
        self.tool_use_id.is_some()
            && self.same_scope(other)
            && self.tool_use_id == other.tool_use_id
    }

    fn fallback_match(&self, other: &Self) -> bool {
        // Merge a question raised by both PreToolUse and PermissionRequest.
        // Keep identical simultaneous permission requests distinct.
        self.pending_kind() != other.pending_kind()
            && self.same_scope(other)
            && self.key == other.key
            && (self.tool_use_id.is_none() || other.tool_use_id.is_none())
    }

    fn matching_request(&self, pending: &[(Event, PathBuf)]) -> Option<usize> {
        if self.tool_use_id.is_some() {
            if let Some(index) = pending.iter().position(|(other, _)| self.same_call(other)) {
                return Some(index);
            }
        }
        pending
            .iter()
            .enumerate()
            .filter(|(_, (other, _))| self.fallback_match(other))
            // A request approved in the tray may finish ahead of an earlier
            // identical request that is still waiting for a decision.
            .min_by_key(|(_, (other, _))| other.dismissed_kind.is_none())
            .map(|(index, _)| index)
    }
}

/// Match only the quoted Gauge executable invocation written by our installer.
fn gauge_hook(handler: &Value, provider: &str) -> Option<bool> {
    let command = handler["command"].as_str()?;
    let plain = command.strip_suffix(" --tray-approval");
    let suffix = format!("/gauge' --hook {}", provider.to_ascii_lowercase());
    let path = plain
        .unwrap_or(command)
        .strip_prefix('\'')?
        .strip_suffix(&suffix)?;
    // Reject command pipelines that happen to end in the same suffix.
    (!path.replace("'\\''", "").contains('\'')).then_some(plain.is_some())
}

pub fn hook_config(config: Value, provider: &str, executable: &Path) -> Result<Value, String> {
    hook_config_with_approvals(config, provider, executable, false)
}

fn hook_config_with_approvals(
    mut config: Value,
    provider: &str,
    executable: &Path,
    enabled: bool,
) -> Result<Value, String> {
    let object = config
        .as_object_mut()
        .ok_or("hook configuration must be a JSON object")?;
    let hooks = object
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("hooks must be an object")?;
    let quoted = format!("'{}'", executable.to_string_lossy().replace('\'', "'\\''"));
    let command = format!("{quoted} --hook {}", provider.to_ascii_lowercase());
    let mut names = vec![
        "PermissionRequest",
        "PreToolUse",
        "PostToolUse",
        "UserPromptSubmit",
        "SessionStart",
        "SessionEnd",
        "Stop",
    ];
    if provider == "Codex" {
        names.push("Interrupt");
    } else {
        names.push("PostToolUseFailure");
        // Older Claude releases reject these keys, even with empty arrays.
        // Migrate our previous installation without deleting other handlers.
        for event in ["PermissionDenied", "Elicitation", "ElicitationResult"] {
            if let Some(groups) = hooks.get_mut(event).and_then(Value::as_array_mut) {
                for group in groups.iter_mut() {
                    if let Some(handlers) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                        handlers.retain(|h| gauge_hook(h, provider).is_none());
                    }
                }
                groups.retain(|g| g["hooks"].as_array().is_none_or(|h| !h.is_empty()));
                if groups.is_empty() {
                    hooks.remove(event);
                }
            }
        }
    }
    for name in names {
        let groups = hooks
            .entry(name)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| format!("{name} hooks must be an array"))?;
        // Exact ownership marker is the Gauge command suffix; preserve other handlers in groups.
        for group in groups.iter_mut() {
            if let Some(handlers) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                handlers.retain(|h| gauge_hook(h, provider).is_none());
            }
        }
        groups.retain(|g| g["hooks"].as_array().is_none_or(|h| !h.is_empty()));
        let mut group = json!({"hooks":[{"type":"command","command":command,"timeout":3}]});
        if enabled && name == "PermissionRequest" {
            group["hooks"][0]["command"] = json!(format!("{command} --tray-approval"));
            group["hooks"][0]["timeout"] = json!(35);
        }
        if name == "PreToolUse" {
            group["matcher"] = json!("AskUserQuestion|ExitPlanMode|.*request_user_input.*");
        }
        groups.push(group);
    }
    Ok(config)
}
const HOOK_FILES: [(&str, &str); 2] = [("Codex", "hooks.json"), ("Claude", "settings.json")];

/// Whether either agent has Gauge handlers; this is not a trust/health check.
pub fn hooks_installed() -> bool {
    installed(None, false)
}

pub fn tray_approvals_installed() -> bool {
    installed(None, true)
}

pub fn provider_approvals_installed(provider: &str) -> bool {
    installed(Some(provider), true)
}

fn installed(only: Option<&str>, approvals_only: bool) -> bool {
    HOOK_FILES
        .into_iter()
        .filter(|(name, _)| only.is_none_or(|provider| provider == *name))
        .any(|(provider, file)| {
            let path = crate::activity::provider_root(provider).join(file);
            fs::read(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .is_some_and(|config| has_hook(&config, provider, approvals_only))
        })
}

fn has_hook(config: &Value, provider: &str, approvals_only: bool) -> bool {
    let Some(hooks) = config["hooks"].as_object() else {
        return false;
    };
    hooks
        .iter()
        .filter(|(name, _)| !approvals_only || *name == "PermissionRequest")
        .flat_map(|(_, groups)| groups.as_array().into_iter().flatten())
        .flat_map(|group| group["hooks"].as_array().into_iter().flatten())
        .any(|h| gauge_hook(h, provider).is_some_and(|enabled| !approvals_only || enabled))
}

pub fn install_hooks() -> Result<(), String> {
    install_hooks_with_approvals(false)
}

pub fn install_hooks_with_approvals(enabled: bool) -> Result<(), String> {
    let exe = crate::executable::persistent_executable()?;
    // Validate both files before modifying either one.
    let mut writes = Vec::new();
    for (provider, file) in HOOK_FILES {
        let path = crate::activity::provider_root(provider).join(file);
        let old = match fs::read(&path) {
            Ok(b) => Some(b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.to_string()),
        };
        let value = match &old {
            Some(b) => serde_json::from_slice(b).map_err(|e| format!("{}: {e}", path.display()))?,
            None => json!({}),
        };
        let updated = hook_config_with_approvals(value, provider, &exe, enabled)?;
        writes.push((
            path,
            old,
            serde_json::to_vec_pretty(&updated).map_err(|e| e.to_string())?,
        ));
    }
    for (path, old, bytes) in writes {
        fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        if let Some(old) = old {
            private_write(&path.with_extension(format!("gauge-backup-{suffix}")), &old)?;
        }
        let tmp = path.with_extension(format!("gauge-{suffix}.tmp"));
        private_write(&tmp, &bytes)?;
        fs::rename(&tmp, &path).map_err(|e| format!("Could not update {}: {e}. Some hooks may already be installed; retry setup after resolving this error.", path.display()))?;
    }
    Ok(())
}
fn private_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut f| f.write_all(bytes))
        .map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn permission_and_question_lifecycle_isolated_by_session() {
        let dir = std::env::temp_dir().join(format!("gauge-attention-test-{}", std::process::id()));
        let v = json!({"session_id":"one","hook_event_name":"PermissionRequest","tool_name":"Bash","tool_input":{"command":"npm test"},"cwd":"/project"});
        save(&dir, event("Codex", &v).unwrap()).unwrap();
        let mut second = v.clone();
        second["session_id"] = json!("two");
        save(&dir, event("Codex", &second).unwrap()).unwrap();
        let enabled = crate::config::ProviderConfig::default();
        assert_eq!(read(&dir, &enabled, crate::now_seconds()).requests.len(), 2);
        assert!(read(
            &dir,
            &crate::config::ProviderConfig {
                codex: false,
                claude: true,
                cursor: true,
            },
            crate::now_seconds()
        )
        .requests
        .is_empty());
        let mut done = v;
        done["hook_event_name"] = json!("PostToolUse");
        save(&dir, event("Codex", &done).unwrap()).unwrap();
        let remaining = read(&dir, &enabled, crate::now_seconds());
        assert_eq!(remaining.requests.len(), 1);
        assert_eq!(remaining.requests[0].session, "two");
        second["hook_event_name"] = json!("Stop");
        save(&dir, event("Codex", &second).unwrap()).unwrap();
        assert!(read(&dir, &enabled, crate::now_seconds())
            .requests
            .is_empty());
        let ask = json!({"session_id":"three","hook_event_name":"PreToolUse","tool_name":"AskUserQuestion","tool_input":{"questions":[{"question":"Which target?"}]}});
        let request = event("Claude", &ask).unwrap().request.unwrap();
        assert_eq!(request.message, "Which target?");
        assert_eq!(request.kind, "Input");
        fs::remove_dir_all(dir).unwrap();
    }
    fn event_dir() -> PathBuf {
        std::env::temp_dir().join(format!("gauge-events-{}", getrandom::u64().unwrap()))
    }

    #[test]
    fn command_completions_ignore_approval_only_fields_and_match_one_request() {
        let dir = event_dir();
        let request = json!({"session_id":"one","turn_id":"a","hook_event_name":"PermissionRequest",
            "tool_name":"Bash", "tool_input":{"description":"Run tests", "command":"cargo test", "sandbox_permissions":"require_escalated"}});
        let done = json!({"session_id":"one","turn_id":"a","hook_event_name":"PostToolUse",
            "tool_name":"Bash","tool_use_id":"call-3","tool_input":{"command":"cargo test"}});
        let enabled = crate::config::ProviderConfig::default();
        for provider in ["Codex", "Claude"] {
            let first = save(&dir, event(provider, &request).unwrap())
                .unwrap()
                .unwrap();
            let second = save(&dir, event(provider, &request).unwrap())
                .unwrap()
                .unwrap();
            assert_ne!(first.id, second.id);
            save(&dir, event(provider, &done).unwrap()).unwrap();
            std::thread::scope(|scope| {
                for _ in 0..4 {
                    scope.spawn(|| {
                        let result = read(&dir, &enabled, crate::now_seconds());
                        assert!(result.errors.is_empty());
                        assert_eq!(result.requests.len(), 1);
                        assert_eq!(result.requests[0].id, second.id);
                        assert!(result.requests[0].requires_agent);
                    });
                }
            });
            dismiss_in(&dir, &first).unwrap();
            assert_eq!(read(&dir, &enabled, crate::now_seconds()).requests.len(), 1);
            dismiss_in(&dir, &second).unwrap();
            assert!(read(&dir, &enabled, crate::now_seconds())
                .requests
                .is_empty());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn completion_after_tray_approval_preserves_the_other_identical_request() {
        let dir = event_dir();
        let mut v = json!({"session_id":"one","turn_id":"a","hook_event_name":"PermissionRequest",
            "tool_name":"Bash", "tool_input":{"description":"Private details", "command":"cargo test"}});
        let first = save(&dir, event("Codex", &v).unwrap()).unwrap().unwrap();
        let second = save(&dir, event("Codex", &v).unwrap()).unwrap().unwrap();
        dismiss_in(&dir, &second).unwrap();
        dismiss_in(&dir, &second).unwrap();
        let marker = dir.join(format!("{}.json", second.id));
        assert!(!fs::read_to_string(&marker)
            .unwrap()
            .contains("Private details"));
        let enabled = crate::config::ProviderConfig::default();
        let visible = read(&dir, &enabled, crate::now_seconds());
        assert_eq!(visible.requests.len(), 1);
        assert_eq!(visible.requests[0].id, first.id);
        v["hook_event_name"] = json!("PostToolUse");
        v["tool_use_id"] = json!("call-2");
        save(&dir, event("Codex", &v).unwrap()).unwrap();
        let pending = read(&dir, &enabled, crate::now_seconds());
        assert_eq!(pending.requests.len(), 1);
        assert_eq!(pending.requests[0].id, first.id);
        assert!(!marker.exists());
        v["tool_use_id"] = json!("call-1");
        save(&dir, event("Codex", &v).unwrap()).unwrap();
        assert!(read(&dir, &enabled, crate::now_seconds())
            .requests
            .is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn matching_call_id_beats_payload_edits_and_cannot_cross_turns() {
        let dir = event_dir();
        let mut question = json!({"session_id":"s","turn_id":"a","hook_event_name":"PreToolUse",
            "tool_use_id":"one","tool_name":"AskUserQuestion", "tool_input":{"questions":[{"question":"Which?"}]}});
        save(&dir, event("Claude", &question).unwrap()).unwrap();
        question["turn_id"] = json!("b");
        save(&dir, event("Claude", &question).unwrap()).unwrap();
        question["tool_use_id"] = json!("two");
        let second = save(&dir, event("Claude", &question).unwrap())
            .unwrap()
            .unwrap();
        question["tool_use_id"] = json!("one");
        question["hook_event_name"] = json!("PostToolUseFailure");
        question["tool_input"] = Value::Null;
        save(&dir, event("Claude", &question).unwrap()).unwrap();
        let enabled = crate::config::ProviderConfig::default();
        assert_eq!(read(&dir, &enabled, crate::now_seconds()).requests.len(), 2);
        save(
            &dir,
            event(
                "Claude",
                &json!({"session_id":"s","turn_id":"a", "hook_event_name":"Stop"}),
            )
            .unwrap(),
        )
        .unwrap();
        let pending = read(&dir, &enabled, crate::now_seconds());
        assert_eq!(pending.requests.len(), 1);
        assert_eq!(pending.requests[0].id, second.id);
        let later = crate::now_seconds() + REQUEST_TTL_SECONDS;
        assert!(read(&dir, &enabled, later).requests.is_empty());
        assert!(!fs::read_dir(&dir).unwrap().any(|f| f
            .unwrap()
            .path()
            .extension()
            .is_some_and(|ext| ext == "json")));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_async_submission_clears_but_delivery_ack_does_not() {
        let mut submitted = json!({"session_id":"s", "tool_name":"request_user_input_async",
            "hook_event_name":"PostToolUse", "tool_response":{"accepted":true}});
        assert!(event("Codex", &submitted).is_none());
        submitted["tool_response"]["accepted"] = json!(false);
        assert!(event("Codex", &submitted).unwrap().request.is_none());
        submitted["hook_event_name"] = json!("PostToolUseFailure");
        assert!(event("Codex", &submitted).unwrap().request.is_none());
    }

    #[test]
    fn approvals_toggle_only_the_permission_hook_and_reinstall_is_idempotent() {
        for provider in ["Codex", "Claude"] {
            let path = Path::new("/tmp/Gauge's app/gauge");
            let initial = json!({"hooks":{"PermissionRequest":[{"hooks":[{"type":"command", "command":"other --hook codex"}]}]}});
            let plain = hook_config(initial, provider, path).unwrap();
            let active = hook_config_with_approvals(plain.clone(), provider, path, true).unwrap();
            assert!(has_hook(&plain, provider, false));
            assert!(!has_hook(&plain, provider, true));
            assert!(has_hook(&active, provider, true));
            assert_eq!(
                active["hooks"]["PermissionRequest"][1]["hooks"][0]["timeout"],
                35
            );
            assert_eq!(active.to_string().matches(" --tray-approval").count(), 1);
            assert_eq!(
                hook_config_with_approvals(active.clone(), provider, path, true).unwrap(),
                active
            );
            assert_eq!(hook_config(active, provider, path).unwrap(), plain);
        }
    }

    #[test]
    fn normal_tools_do_not_raise_alerts_and_disabled_providers_are_hidden() {
        assert!(event(
            "Codex",
            &json!({"session_id":"s","hook_event_name":"PreToolUse","tool_name":"Bash"})
        )
        .is_none());
        assert!(event("Codex", &json!({"hook_event_name":"PermissionRequest"})).is_none());
    }
    #[test]
    fn claude_setup_migrates_unsupported_events_and_preserves_other_handlers() {
        let gauge = json!({"type":"command","command":"'/tmp/gauge' --hook claude"});
        let other = json!({"type":"command","command":"other-tool"});
        let old = json!({"theme":"dark","hooks":{
            "Elicitation":[{"hooks":[gauge.clone()]}],
            "ElicitationResult":[{"hooks":[gauge.clone()]}],
            "PermissionDenied":[{"hooks":[gauge,other.clone()]}]
        }});
        let updated = hook_config(old, "Claude", Path::new("/tmp/gauge")).unwrap();
        assert!(updated["hooks"].get("Elicitation").is_none());
        assert!(updated["hooks"].get("ElicitationResult").is_none());
        assert_eq!(
            updated["hooks"]["PermissionDenied"][0]["hooks"],
            json!([other])
        );
        assert_eq!(updated["theme"], "dark");
        let fresh = hook_config(json!({}), "Claude", Path::new("/tmp/gauge")).unwrap();
        for event in ["Elicitation", "ElicitationResult", "PermissionDenied"] {
            assert!(fresh["hooks"].get(event).is_none());
        }
        assert!(fresh["hooks"]["PermissionRequest"].is_array());
        assert_eq!(
            hook_config(fresh.clone(), "Claude", Path::new("/tmp/gauge")).unwrap(),
            fresh
        );
    }

    #[test]
    fn reinstall_replaces_versioned_hook_paths_for_both_providers() {
        let old = Path::new("/opt/homebrew/Cellar/gauge/0.1.5/Gauge.app/Contents/MacOS/gauge");
        let stable = Path::new("/opt/homebrew/opt/gauge/Gauge.app/Contents/MacOS/gauge");
        for provider in ["Codex", "Claude"] {
            let original = json!({"hooks":{"PermissionRequest":[{"hooks":[{"type":"command","command":"existing-tool"}]}]}});
            let previous = hook_config(original, provider, old).unwrap();
            let updated = hook_config(previous, provider, stable).unwrap();
            let serialized = updated.to_string();
            assert!(!serialized.contains("/Cellar/"));
            assert!(serialized.contains(stable.to_str().unwrap()));
            assert!(serialized.contains("existing-tool"));
            assert_eq!(
                hook_config(updated.clone(), provider, stable).unwrap(),
                updated
            );
        }
    }

    #[test]
    fn install_is_idempotent_and_preserves_user_hooks() {
        let original = json!({"theme":"dark","hooks":{"PermissionRequest":[{"hooks":[{"type":"command","command":"existing-tool"}]}]}});
        let first = hook_config(original, "Codex", Path::new("/tmp/Gauge's app/gauge")).unwrap();
        let second =
            hook_config(first.clone(), "Codex", Path::new("/tmp/Gauge's app/gauge")).unwrap();
        assert_eq!(first, second);
        assert_eq!(second["theme"], "dark");
        assert_eq!(
            second["hooks"]["PermissionRequest"][0]["hooks"][0]["command"],
            "existing-tool"
        );
        assert!(
            second["hooks"]["PermissionRequest"][1]["hooks"][0]["command"]
                .as_str()
                .unwrap()
                .contains("'\\''")
        );
        assert!(hook_config(json!({"hooks":[]}), "Codex", Path::new("/tmp/gauge")).is_err());
    }
}
