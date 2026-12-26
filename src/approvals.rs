//! A pending permission is a single live socket, never a writable "allow" file.
//! Only the waiting --tray-approval process may answer its own agent.
use crate::{post_action, review_ui, AppAction};
use gauge::attention::{self, Request};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt},
        io::AsRawFd,
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

const WAIT: Duration = Duration::from_secs(25);
const IO_LIMIT: Duration = Duration::from_secs(1);
const MAX_PACKET: usize = 16 * 1024;
const EXPIRED: &str =
    "This request is no longer waiting in Gauge. Check the original agent session.";
const ALLOW_ONCE: &str = r#"{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}"#;

#[derive(Serialize, Deserialize)]
struct Review {
    id: String,
    provider: String,
    session: String,
    details: String,
}

impl Review {
    fn from_hook(request: &Request, input: &Value) -> Option<Self> {
        let tool = input["tool_name"].as_str()?;
        let args = input["tool_input"].as_object()?;
        if input["hook_event_name"] != "PermissionRequest"
            || request.kind != "Approval"
            || request.requires_agent
            || input["session_id"] != request.session
            || input["cwd"].as_str()?.is_empty()
            || tool.trim().is_empty()
            || tool.contains("request_user_input")
            || matches!(tool, "AskUserQuestion" | "ExitPlanMode")
            || args.is_empty()
            || (matches!(tool, "Bash" | "apply_patch")
                && args
                    .get("command")
                    .and_then(Value::as_str)
                    .is_none_or(|s| s.trim().is_empty()))
        {
            return None;
        }
        // Never approve based on a truncated preview, summary or description.
        let details = serde_json::to_string_pretty(&json!({
            "cwd": input["cwd"], "session": request.session,
            "tool": tool, "tool_input": args,
        }))
        .ok()?;
        // Leave hard-to-inspect payloads to the native agent.
        if details.len() > 8192
            || details.contains(['\u{061c}', '\u{200b}', '\u{200e}', '\u{200f}'])
            || details
                .chars()
                .any(|c| matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        {
            return None;
        }
        Some(Self {
            id: request.id.clone(),
            provider: request.provider.clone(),
            session: request.session.clone(),
            details,
        })
    }

    fn matches(&self, request: &Request) -> bool {
        !request.requires_agent
            && request.id == self.id
            && request.session == self.session
            && request.provider == self.provider
            && request.kind == "Approval"
    }
}

fn enabled(provider: &str) -> bool {
    gauge::config::load_or_create().is_ok_and(|config| match provider {
        "Codex" => config.providers.codex,
        "Claude" => config.providers.claude,
        _ => false,
    }) && attention::provider_approvals_installed(provider)
}

pub fn receive(provider: &str) -> Result<(), String> {
    let input = attention::read_input()?;
    let Some(request) = attention::record(provider, &input)? else {
        return Ok(());
    };
    let Some(review) = Review::from_hook(&request, &input) else {
        return Ok(());
    };
    if !enabled(provider) {
        return Ok(());
    }
    let Ok(socket) = socket_path().and_then(UnixStream::connect) else {
        return Ok(());
    };
    if !gauge_peer(&socket) {
        return Ok(());
    }
    let started = Instant::now();
    if ask(socket, &review, WAIT).unwrap_or(false) && enabled(provider) {
        // Recheck after the modal: a terminal action or another hook may have
        // completed this tool or closed its session in the meantime.
        let current = attention::collect(&crate::providers());
        if current.errors.is_empty()
            && current.requests.iter().any(|r| review.matches(r))
            && started.elapsed() < WAIT
            && gauge::now_seconds().saturating_sub(request.created_at) <= WAIT.as_secs()
        {
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "{ALLOW_ONCE}")
                .and_then(|_| stdout.flush())
                .map_err(|e| e.to_string())?;
            attention::dismiss(&request)?;
        }
    }
    Ok(())
}

fn ask(mut socket: UnixStream, review: &Review, timeout: Duration) -> io::Result<bool> {
    let bytes = serde_json::to_vec(review)?;
    if bytes.len() > MAX_PACKET || review.id.is_empty() {
        return Ok(false);
    }
    socket.set_write_timeout(Some(IO_LIMIT))?;
    socket.write_all(&(bytes.len() as u32).to_be_bytes())?;
    socket.write_all(&bytes)?;
    socket.set_read_timeout(Some(timeout))?;
    // Only the server handling this exact random event ID can echo it back.
    let mut answer = vec![0; review.id.len()];
    socket.read_exact(&mut answer)?;
    Ok(answer == review.id.as_bytes())
}

fn socket_path() -> io::Result<PathBuf> {
    let dir = gauge::config::path()
        .map_err(io::Error::other)?
        .with_file_name("reviews");
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&dir)?;
    let info = dir.symlink_metadata()?;
    if !info.is_dir() || info.uid() != unsafe { libc::geteuid() } || info.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Gauge reviews directory must be private",
        ));
    }
    Ok(dir.join("tray.sock"))
}

/// Check both directions. Another process on the Mac must not be able to
/// impersonate the menu bar by binding a socket when Gauge isn't running.
fn gauge_peer(socket: &UnixStream) -> bool {
    let mut pid: libc::pid_t = 0;
    let mut length = size_of_val(&pid) as libc::socklen_t;
    let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let mut uid = 0;
    let mut gid = 0;
    let fd = socket.as_raw_fd();
    // SAFETY: output buffers are initialized and sized as required by the
    // macOS APIs. The socket remains borrowed and open throughout.
    let n = unsafe {
        if libc::getpeereid(fd, &mut uid, &mut gid) != 0
            || uid != libc::geteuid()
            || libc::getsockopt(
                fd,
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&mut pid as *mut libc::pid_t).cast(),
                &mut length,
            ) != 0
            || pid <= 0
        {
            return false;
        }
        libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32)
    };
    use std::os::unix::ffi::OsStrExt;
    n > 0
        && std::env::current_exe()
            .and_then(fs::canonicalize)
            .is_ok_and(|exe| exe.as_os_str().as_bytes() == &path[..n as usize])
}

struct Pending {
    review: Review,
    socket: UnixStream,
    expires: Instant,
}

static LIVE: LazyLock<Mutex<HashMap<String, Pending>>> = LazyLock::new(Mutex::default);

/// Snapshot IDs before reading the journal. A hook that registered during
/// the scan may not have appeared in its directory listing.
pub fn collect_attention() -> attention::Attention {
    let ids: Vec<_> = LIVE.lock().unwrap().keys().cloned().collect();
    let snapshot = attention::collect(&crate::providers());
    if snapshot.errors.is_empty() {
        for id in ids {
            if !snapshot
                .requests
                .iter()
                .any(|r| r.id == id && !r.requires_agent)
            {
                defer(&id);
            }
        }
    }
    snapshot
}

pub fn start() -> io::Result<()> {
    let path = socket_path()?;
    if let Ok(meta) = path.symlink_metadata() {
        if meta.file_type().is_socket()
            && UnixStream::connect(&path)
                .is_err_and(|e| e.kind() == io::ErrorKind::ConnectionRefused)
        {
            fs::remove_file(&path)?;
        }
    }
    let listener = UnixListener::bind(path)?;
    std::thread::Builder::new()
        .name("gauge-reviews".into())
        .spawn(move || {
            for socket in listener.incoming().flatten() {
                if !gauge_peer(&socket) || LIVE.lock().unwrap().len() >= 16 {
                    continue;
                }
                std::thread::spawn(move || {
                    let _ = serve(socket);
                });
            }
        })?;
    Ok(())
}

fn serve(mut socket: UnixStream) -> io::Result<()> {
    socket.set_read_timeout(Some(IO_LIMIT))?;
    let mut len = [0u8; 4];
    socket.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len > MAX_PACKET {
        return Ok(());
    }
    let mut bytes = vec![0; len];
    socket.read_exact(&mut bytes)?;
    let review: Review = serde_json::from_slice(&bytes)?;
    let id = review.id.clone();
    let wait = WAIT - IO_LIMIT;
    socket.set_read_timeout(Some(wait))?;
    socket.set_write_timeout(Some(IO_LIMIT))?;
    {
        let mut live = LIVE.lock().unwrap();
        if live.contains_key(&id) || live.len() >= 16 {
            return Ok(());
        }
        live.insert(
            id.clone(),
            Pending {
                review,
                socket: socket.try_clone()?,
                expires: Instant::now() + wait,
            },
        );
    }
    post_action(AppAction::ReviewsChanged);
    // The hook never sends a second packet. EOF, timeout and any unexpected
    // input all revoke this particular offer, even during an AppKit modal.
    let _ = socket.read(&mut [0]);
    LIVE.lock().unwrap().remove(&id);
    post_action(AppAction::ReviewsChanged);
    Ok(())
}

pub fn is_live(id: &str) -> bool {
    LIVE.lock()
        .unwrap()
        .get(id)
        .is_some_and(|p| Instant::now() < p.expires)
}

pub fn defer(id: &str) {
    if let Some(pending) = LIVE.lock().unwrap().remove(id) {
        let _ = pending.socket.shutdown(Shutdown::Both);
    }
}

pub fn defer_all() {
    for (_, pending) in LIVE.lock().unwrap().drain() {
        let _ = pending.socket.shutdown(Shutdown::Both);
    }
}

pub fn review(request: &Request) -> Result<(), &'static str> {
    let details = LIVE
        .lock()
        .unwrap()
        .get(&request.id)
        .filter(|p| p.review.matches(request) && Instant::now() < p.expires)
        .map(|p| p.review.details.clone())
        .ok_or(EXPIRED)?;
    let approve = review_ui::confirm_review(&request.provider, &details, &request.id);
    if !approve {
        defer(&request.id);
        return Ok(());
    }
    if !enabled(&request.provider) {
        defer(&request.id);
        return Err(EXPIRED);
    }
    answer(request, &details)
}

fn answer(request: &Request, details: &str) -> Result<(), &'static str> {
    let mut pending = LIVE.lock().unwrap().remove(&request.id).ok_or(EXPIRED)?;
    let result = if pending.review.matches(request)
        && pending.review.details == details
        && Instant::now() < pending.expires
    {
        pending
            .socket
            .write_all(request.id.as_bytes())
            .map_err(|_| EXPIRED)
    } else {
        Err(EXPIRED)
    };
    let _ = pending.socket.shutdown(Shutdown::Both);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example(id: &str) -> (Request, Value) {
        let request = Request {
            id: id.into(),
            provider: "Codex".into(),
            session: "session".into(),
            project: "/test".into(),
            message: "An untrusted summary".into(),
            kind: "Approval".into(),
            created_at: gauge::now_seconds(),
            requires_agent: false,
        };
        let input = json!({
            "hook_event_name":"PermissionRequest","session_id":"session","cwd":"/test",
            "tool_name":"Bash","tool_input":{"command":"echo test","description":"untrusted"}
        });
        (request, input)
    }

    #[test]
    fn review_requires_inspectable_permission_payload() {
        let (request, input) = example("review");
        let review = Review::from_hook(&request, &input).unwrap();
        let details: Value = serde_json::from_str(&review.details).unwrap();
        assert_eq!(details["cwd"], "/test");
        assert_eq!(details["tool_input"], input["tool_input"]);
        for (key, value) in [
            ("hook_event_name", json!("Notification")),
            ("hook_event_name", json!("PreToolUse")),
            ("tool_name", json!("AskUserQuestion")),
            ("tool_name", json!("ExitPlanMode")),
            ("tool_name", json!("mcp__agent__request_user_input_async")),
            ("tool_input", json!({"description":"missing command"})),
            ("tool_input", json!({"command":"x".repeat(9000)})),
            ("tool_input", json!({"command":"echo \u{202e} test"})),
            ("session_id", json!("other")),
            ("cwd", Value::Null),
        ] {
            let mut changed = input.clone();
            changed[key] = value;
            assert!(Review::from_hook(&request, &changed).is_none(), "{key}");
        }
        assert_eq!(
            serde_json::from_str::<Value>(ALLOW_ONCE).unwrap(),
            json!({"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}})
        );
    }

    #[test]
    fn live_hook_round_trip_and_stale_response() {
        use std::process::{Command, Stdio};
        // Run the actual hook parser in a second process of the same executable.
        // No real agent, user settings, transcript or tool is involved.
        if let Ok(provider) = std::env::var("GAUGE_TEST_HOOK") {
            crate::run(["--hook".into(), provider, "--tray-approval".into()].into_iter()).unwrap();
            return;
        }
        let home = PathBuf::from(format!("/private/tmp/g{:x}", getrandom::u64().unwrap()));
        fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
        let gauge = home.join("Library/Application Support/Gauge");
        let dir = gauge.join("reviews");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .unwrap();
        let listener = UnixListener::bind(dir.join("tray.sock")).unwrap();
        listener.set_nonblocking(true).unwrap();
        for (provider, file) in [("codex", "hooks.json"), ("claude", "settings.json")] {
            let config = json!({"hooks":{"PermissionRequest":[{"hooks":[{
                "type":"command", "command":format!("'/test/gauge' --hook {provider} --tray-approval")
            }]}]}});
            fs::write(home.join(file), config.to_string()).unwrap();
            let launch = |input: &Value| {
                let mut child = Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "approvals::tests::live_hook_round_trip_and_stale_response",
                        "--nocapture",
                    ])
                    .env("HOME", &home)
                    .env("CODEX_HOME", &home)
                    .env("CLAUDE_CONFIG_DIR", &home)
                    .env("GAUGE_TEST_HOOK", provider)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .unwrap();
                child
                    .stdin
                    .take()
                    .unwrap()
                    .write_all(input.to_string().as_bytes())
                    .unwrap();
                child
            };
            for case in ["live", "ambiguous", "completed"] {
                let (_, mut input) = example("round-trip");
                if case == "completed" {
                    input["tool_use_id"] = json!("specific-call");
                }
                let child = launch(&input);
                let start = Instant::now();
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(e)
                            if e.kind() == io::ErrorKind::WouldBlock
                                && start.elapsed() < Duration::from_secs(4) =>
                        {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(e) => panic!("waiting for {provider} hook: {e}"),
                    }
                };
                socket.set_nonblocking(false).unwrap();
                socket.set_read_timeout(Some(IO_LIMIT)).unwrap();
                assert!(gauge_peer(&socket));
                let mut len = [0; 4];
                socket.read_exact(&mut len).unwrap();
                let mut data = vec![0; u32::from_be_bytes(len) as usize];
                socket.read_exact(&mut data).unwrap();
                let review: Review = serde_json::from_slice(&data).unwrap();
                if case != "live" {
                    // Deliver the real completion hook before the stale decision.
                    input["hook_event_name"] = json!("PostToolUse");
                    input["tool_input"]
                        .as_object_mut()
                        .unwrap()
                        .remove("description");
                    assert!(launch(&input).wait().unwrap().success());
                }
                socket.write_all(review.id.as_bytes()).unwrap();
                let result = child.wait_with_output().unwrap();
                assert!(result.status.success());
                let stdout = String::from_utf8(result.stdout).unwrap();
                assert_eq!(
                    stdout.matches(ALLOW_ONCE).count(),
                    usize::from(case == "live"),
                    "{case}"
                );
            }
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn only_the_live_exact_request_can_be_answered_once() {
        for case in [
            "approved",
            "deferred",
            "expired",
            "session-mismatch",
            "changed-input",
        ] {
            let (mut request, input) = example(case);
            let review = Review::from_hook(&request, &input).unwrap();
            let mut details = review.details.clone();
            let (client, server) = UnixStream::pair().unwrap();
            let serve_thread = std::thread::spawn(move || serve(server).unwrap());
            let hook = std::thread::spawn(move || {
                ask(client, &review, Duration::from_secs(2)).unwrap_or(false)
            });
            let start = Instant::now();
            while !is_live(case) {
                assert!(start.elapsed() < Duration::from_secs(1));
                std::thread::sleep(Duration::from_millis(1));
            }
            match case {
                "deferred" => defer(case),
                "expired" => LIVE.lock().unwrap().get_mut(case).unwrap().expires = Instant::now(),
                "session-mismatch" => request.session = "other".into(),
                "changed-input" => details.push('!'),
                _ => {}
            }
            assert_eq!(
                answer(&request, &details).is_ok(),
                case == "approved",
                "{case}"
            );
            assert!(answer(&request, &details).is_err());
            assert_eq!(hook.join().unwrap(), case == "approved", "{case}");
            serve_thread.join().unwrap();
            assert!(!is_live(case));
        }
    }

    #[test]
    fn a_hook_disconnect_revokes_the_offer() {
        let (request, input) = example("timeout");
        let review = Review::from_hook(&request, &input).unwrap();
        let (client, server) = UnixStream::pair().unwrap();
        let worker = std::thread::spawn(move || serve(server).unwrap());
        assert!(!ask(client, &review, Duration::from_millis(30)).unwrap_or(false));
        worker.join().unwrap();
        assert!(!is_live(&request.id));
        assert!(answer(&request, &review.details).is_err());
    }
}
