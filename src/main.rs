mod activity_window;
mod approvals;
#[cfg(target_os = "macos")]
mod canvas;
mod login_item;
#[cfg(target_os = "macos")]
mod popover;
mod review_ui;
#[cfg(target_os = "macos")]
mod settings_window;

use gauge::{
    config, dashboard::DashboardSnapshot, fetch_enabled, meter_groups, now_seconds, summary,
    tray_summary, MeterGroup, Usage,
};
use std::{
    env, process,
    sync::{mpsc, OnceLock},
    time::{Duration, Instant},
};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use winit::{
    event::{Event, StartCause},
    event_loop::{ControlFlow, EventLoop},
    platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS},
};

const HELP: &str = "Gauge\n\
    \n\
    gauge                  Show remaining agent quota\n\
    gauge --json           Print the same data as JSON\n\
    gauge --tray           Keep it in the menu bar\n\
    gauge --settings       Open the settings file in an editor\n\
    gauge --stats          Token history and pending requests as JSON\n\
    gauge --install-hooks  Enable attention monitoring for both agents\n\
    gauge --version        Print the version";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Cli,
    Json,
    Tray,
    Settings,
    Stats,
    InstallHooks,
}

fn main() {
    if let Err(error) = run(env::args().skip(1)) {
        eprintln!("{error}");
        process::exit(1);
    }
}

fn run(args: impl Iterator<Item = String>) -> Result<(), String> {
    let mut args = args.peekable();
    if args.peek().is_some_and(|arg| arg == "--hook") {
        args.next();
        let provider = match args.next().as_deref() {
            Some("codex") => "Codex",
            Some("claude") => "Claude",
            _ => return Err("expected --hook codex|claude".into()),
        };
        // Only the explicit opt-in, synchronous hook can return a decision.
        let result = match (args.next().as_deref(), args.next()) {
            (None, None) => gauge::attention::receive(provider),
            (Some("--tray-approval"), None) => approvals::receive(provider),
            _ => Err("unexpected hook arguments".into()),
        };
        if let Err(e) = result {
            eprintln!("Gauge hook: {e}");
        }
        return Ok(());
    }
    let mut mode = if args.peek().is_none() && launched_from_app_bundle() {
        Mode::Tray
    } else {
        Mode::Cli
    };

    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{HELP}");
                return Ok(());
            }
            "-V" | "--version" => {
                println!("gauge {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "--stats" => set_mode(&mut mode, Mode::Stats)?,
            "--install-hooks" => set_mode(&mut mode, Mode::InstallHooks)?,
            "--json" => set_mode(&mut mode, Mode::Json)?,
            "--tray" => set_mode(&mut mode, Mode::Tray)?,
            "--settings" => set_mode(&mut mode, Mode::Settings)?,
            _ => return Err(format!("unknown argument: {arg}\n\n{HELP}")),
        }
    }

    match mode {
        Mode::Tray => {
            run_tray();
            Ok(())
        }
        Mode::Settings => open_configuration_file(),
        Mode::InstallHooks => {
            gauge::attention::install_hooks()?;
            println!("{}", gauge::attention::HOOK_SETUP_MESSAGE);
            Ok(())
        }
        Mode::Stats => {
            let enabled = providers();
            let data = gauge::activity::Monitoring {
                tokens: gauge::activity::UsageReader::default().collect(&enabled),
                attention: gauge::attention::collect(&enabled),
                ready: true,
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&data).map_err(|e| e.to_string())?
            );
            Ok(())
        }
        Mode::Json => {
            let (usages, errors) = fetch_enabled(&providers());
            println!("{}", quota_json(&usages, &errors));
            Ok(())
        }
        Mode::Cli => {
            let (usages, errors) = fetch_enabled(&providers());

            if usages.is_empty() && errors.is_empty() {
                return Err("Enable a provider in Gauge Settings to see your usage.".into());
            }
            if usages.is_empty() {
                return Err(format!(
                    "failed to fetch any provider data:\n- {}",
                    errors.join("\n- ")
                ));
            }

            println!("{}", summary(&usages));
            for error in errors {
                eprintln!("warning: {error}");
            }
            Ok(())
        }
    }
}

/// The command-line paths honour the same provider switches as the menu bar,
/// falling back to the default providers when settings cannot be read.
fn providers() -> config::ProviderConfig {
    config::load_or_create()
        .map(|config| config.providers)
        .unwrap_or_default()
}

fn launched_from_app_bundle() -> bool {
    // Use argv[0], not current_exe(): Homebrew exposes a CLI symlink to the
    // executable inside Gauge.app, and resolving that symlink would make a
    // plain `gauge` command look like a LaunchServices app launch.
    env::args_os()
        .next()
        .and_then(|path| path.to_str().map(str::to_owned))
        .is_some_and(|path| path.contains(".app/Contents/MacOS/"))
}

fn set_mode(mode: &mut Mode, requested: Mode) -> Result<(), String> {
    if *mode != Mode::Cli && *mode != requested {
        return Err(
            "choose only one mode: --json, --tray, --settings, --stats, or --install-hooks".into(),
        );
    }
    *mode = requested;
    Ok(())
}

fn quota_json(usages: &[Usage], errors: &[String]) -> String {
    let providers: Vec<_> = usages
        .iter()
        .map(|usage| {
            serde_json::json!({
                "name": usage.name,
                "remaining_percent": usage.remaining_percent(),
                "limits": usage.limits.iter().map(|limit| serde_json::json!({
                    "label": limit.label,
                    "used_percent": limit.used_percent,
                    "remaining_percent": limit.remaining_percent(),
                    "resets_at": limit.resets_at,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();

    serde_json::json!({
        "generated_at": now_seconds(),
        "providers": providers,
        "errors": errors,
    })
    .to_string()
}

/// Keep the menu-bar title compact and show every quota in the popover.
#[allow(deprecated)]
fn run_tray() {
    let mut dashboard = DashboardSnapshot::loading();
    let mut snapshot = TraySnapshot::from_dashboard(&dashboard);
    let mut tray: Option<TrayIcon> = None;
    let (actions_tx, actions_rx) = mpsc::channel();
    let _ = ACTIONS.set(actions_tx);
    let mut popover: Option<PopoverUi> = None;
    let mut settings: Option<SettingsWindow> = None;
    let mut activity_window: Option<activity_window::ActivityWindow> = None;
    let event_loop = EventLoop::builder()
        .with_activation_policy(ActivationPolicy::Accessory)
        .build()
        .expect("failed to start event loop");
    let _ = EVENT_LOOP_PROXY.set(event_loop.create_proxy());
    // A channel receiver alone won't wake a sleeping AppKit event loop.
    TrayIconEvent::set_event_handler(Some(|event| {
        if matches!(
            event,
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Down,
                ..
            }
        ) {
            post_action(AppAction::ToggleTray);
        }
    }));
    let monitors = Monitors::start();
    let review_server = approvals::start();
    if let Err(error) = &review_server {
        eprintln!("Tray approvals unavailable: {error}");
    }
    let mut next_tick = Instant::now();
    event_loop.set_control_flow(ControlFlow::Wait);
    let _ = event_loop.run(move |event, target| {
        if let Event::NewEvents(StartCause::Init) = event {
            tray = Some(
                TrayIconBuilder::new()
                    .with_title(&snapshot.title)
                    .with_tooltip("Gauge")
                    .build()
                    .expect("failed to build tray icon"),
            );
            popover = Some(PopoverUi::new());
        }

        let mut redraw = false;
        while let Ok(action) = actions_rx.try_recv() {
            let mut should_refresh = false;
            match action {
                AppAction::ToggleTray => {
                    if let (Some(tray), Some(popover)) = (&tray, &popover) {
                        popover.toggle(tray, &snapshot);
                        if popover.is_shown() {
                            monitors.check_activity();
                            // Monotonic timers can pause while the Mac sleeps.
                            should_refresh =
                                !snapshot.refreshing && now_seconds() >= snapshot.next_refresh_at;
                        }
                    }
                }
                AppAction::Refreshing => {
                    snapshot.refreshing = true;
                    redraw = true;
                }
                AppAction::DashboardUpdated(result) => {
                    dashboard = *result;
                    if let Ok(current) = config::load_or_create() {
                        dashboard.apply_config(current);
                    }
                    snapshot.update(&dashboard);
                    if let Some(window) = settings.as_ref().filter(|window| window.is_visible()) {
                        window.render(&settings_snapshot());
                    }
                    redraw = true;
                }
                AppAction::TokensUpdated(tokens) => {
                    snapshot.monitoring.tokens = tokens;
                    snapshot.monitoring.ready = true;
                    redraw = true;
                }
                AppAction::AttentionUpdated(attention) => {
                    snapshot.monitoring.attention = attention;
                    redraw = true;
                }
                AppAction::ReviewsChanged => {
                    let _ = monitors.attention.try_send(());
                    redraw = true;
                }
                AppAction::Review(id) => {
                    if let Some(popover) = &popover {
                        popover.dismiss();
                    }
                    if let Some(request) = snapshot
                        .monitoring
                        .attention
                        .requests
                        .iter()
                        .find(|r| r.id == id)
                    {
                        if let Err(message) = approvals::review(request) {
                            show_message("Review in the agent", message);
                        }
                    }
                    let _ = monitors.attention.try_send(());
                    redraw = true;
                }
                AppAction::DismissReview(id) => {
                    let requests = &mut snapshot.monitoring.attention.requests;
                    if let Some(index) = requests.iter().position(|r| r.id == id) {
                        approvals::defer(&id);
                        let request = requests.remove(index);
                        std::thread::spawn(move || {
                            if let Err(e) = gauge::attention::dismiss(&request) {
                                post_action(AppAction::DismissFailed(e));
                            }
                            post_action(AppAction::ReviewsChanged);
                        });
                    }
                    redraw = true;
                }
                AppAction::DismissFailed(error) => {
                    show_message("Could not dismiss request", &error)
                }
                AppAction::Activity => {
                    if let Some(popover) = &popover {
                        popover.dismiss();
                    }
                    activity_window
                        .get_or_insert_with(activity_window::ActivityWindow::new)
                        .show(&snapshot.monitoring);
                }
                AppAction::InstallHooks => {
                    if let Some(popover) = &popover {
                        popover.dismiss();
                    }
                    let Some(enabled) =
                        review_ui::choose_hook_mode(gauge::attention::tray_approvals_installed())
                    else {
                        continue;
                    };
                    if enabled {
                        if let Err(error) = &review_server {
                            show_message("Tray approvals unavailable", &error.to_string());
                            continue;
                        }
                    }
                    match gauge::attention::install_hooks_with_approvals(enabled) {
                        Ok(()) => {
                            if let Some(window) =
                                settings.as_ref().filter(|window| window.is_visible())
                            {
                                window.render(&settings_snapshot());
                            }
                            if !enabled {
                                approvals::defer_all();
                            }
                            show_message(
                                "Agent hooks installed",
                                gauge::attention::HOOK_SETUP_MESSAGE,
                            );
                        }
                        Err(e) => show_message("Could not enable monitoring", &e),
                    }
                }
                AppAction::Quit => target.exit(),
                AppAction::Settings => {
                    if let Some(popover) = &popover {
                        popover.dismiss();
                    }
                    let current = settings_snapshot();
                    match &settings {
                        Some(window) => window.show(&current),
                        None => {
                            let window = SettingsWindow::new(&current);
                            window.show(&current);
                            settings = Some(window);
                        }
                    }
                }
                AppAction::OpenConfigurationFile => {
                    if let Err(error) = open_configuration_file() {
                        show_message("Could Not Open Settings", &error);
                    }
                }
                AppAction::SetSwitch(switch, on) => {
                    let applied = match switch {
                        Switch::Codex => config::update(|c| c.providers.codex = on).map(|_| ()),
                        Switch::Claude => config::update(|c| c.providers.claude = on).map(|_| ()),
                        Switch::Cursor => config::update(|c| c.providers.cursor = on).map(|_| ()),
                        Switch::OpenAtLogin => login_item::set_enabled(on),
                    };
                    match applied {
                        Ok(()) => should_refresh = true,
                        Err(error) => show_message("Could Not Save", &error),
                    }
                }
                AppAction::SetRefreshSeconds(seconds) => {
                    match config::update(|config| config.refresh_seconds = seconds) {
                        Ok(_) => should_refresh = true,
                        Err(error) => show_message("Could Not Save", &error),
                    }
                }
                AppAction::Refresh => should_refresh = true,
            }
            if should_refresh {
                // Apply local changes immediately while fresh readings are in flight.
                if let Ok(current) = config::load_or_create() {
                    dashboard.apply_config(current);
                }
                snapshot.update(&dashboard);
                snapshot.refreshing = true;
                if let Some(window) = settings.as_ref().filter(|window| window.is_visible()) {
                    window.render(&settings_snapshot());
                }
                monitors.refresh();
                redraw = true;
            }
        }
        // Update the visible clocks without refetching quota or waking a hidden UI.
        let mut tick = false;
        if matches!(event, Event::AboutToWait) {
            if popover.as_ref().is_some_and(PopoverUi::is_shown)
                || activity_window
                    .as_ref()
                    .is_some_and(|window| window.is_visible())
            {
                let now = Instant::now();
                if now >= next_tick {
                    tick = true;
                    next_tick = now + Duration::from_secs(60 - now_seconds() % 60);
                }
                target.set_control_flow(ControlFlow::WaitUntil(next_tick));
            } else {
                target.set_control_flow(ControlFlow::Wait);
            }
        }
        // Coalesce simultaneous activity, hook, and quota updates into one draw.
        if redraw {
            snapshot
                .monitoring
                .retain_enabled(&dashboard.config.providers);
            if let Some(tray) = &tray {
                tray.set_title(Some(&snapshot.monitoring.title(&snapshot.title)));
            }
        }
        if redraw || tick {
            if let Some(popover) = &popover {
                popover.render(&snapshot);
            }
            if let Some(window) = activity_window.as_mut().filter(|w| w.is_visible()) {
                window.render(&snapshot.monitoring);
            }
        }
    });
}

fn settings_snapshot() -> SettingsSnapshot {
    SettingsSnapshot {
        config: config::load_or_create().unwrap_or_default(),
        open_at_login: login_item::is_enabled(),
    }
}

struct TraySnapshot {
    refreshing: bool,
    quota_errors: Vec<String>,
    monitoring: gauge::activity::Monitoring,
    title: String,
    meters: Vec<MeterGroup>,
    updated_at: u64,
    settings_error: bool,
    next_refresh_at: u64,
}

impl TraySnapshot {
    fn update(&mut self, dashboard: &DashboardSnapshot) {
        let monitoring = std::mem::take(&mut self.monitoring);
        *self = Self::from_dashboard(dashboard);
        self.monitoring = monitoring;
    }

    fn from_dashboard(dashboard: &DashboardSnapshot) -> Self {
        Self {
            monitoring: gauge::activity::Monitoring::default(),
            refreshing: dashboard.generated_at == 0,
            quota_errors: dashboard.quota_errors.clone(),
            // An empty status item becomes unclickable when all quotas hit zero.
            title: match tray_summary(&dashboard.usages) {
                title if !dashboard.usages.is_empty() && !title.is_empty() => title,
                _ => "Gauge".into(),
            },
            meters: meter_groups(&dashboard.usages),
            updated_at: dashboard.generated_at,
            settings_error: dashboard.settings_error.is_some(),
            next_refresh_at: dashboard.next_refresh_at(),
        }
    }
}

/// The single switch vocabulary shared by the settings window and the store.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Switch {
    Codex,
    Claude,
    Cursor,
    OpenAtLogin,
}

impl Switch {
    const ALL: [Switch; 4] = [
        Switch::Codex,
        Switch::Claude,
        Switch::Cursor,
        Switch::OpenAtLogin,
    ];

    fn tag(self) -> isize {
        Self::ALL
            .iter()
            .position(|switch| *switch == self)
            .expect("every switch is listed in ALL") as isize
    }

    fn from_tag(tag: isize) -> Option<Self> {
        usize::try_from(tag)
            .ok()
            .and_then(|tag| Self::ALL.get(tag))
            .copied()
    }
}

enum AppAction {
    ToggleTray,
    Refreshing,
    DashboardUpdated(Box<DashboardSnapshot>),
    ReviewsChanged,
    Review(String),
    DismissReview(String),
    DismissFailed(String),
    Activity,
    InstallHooks,
    TokensUpdated(gauge::activity::TokenStats),
    AttentionUpdated(gauge::attention::Attention),
    Refresh,
    Settings,
    OpenConfigurationFile,
    SetSwitch(Switch, bool),
    SetRefreshSeconds(u64),
    Quit,
}

static ACTIONS: OnceLock<mpsc::Sender<AppAction>> = OnceLock::new();
static EVENT_LOOP_PROXY: OnceLock<winit::event_loop::EventLoopProxy<()>> = OnceLock::new();

fn post_action(action: AppAction) {
    let sent = ACTIONS
        .get()
        .is_some_and(|sender| sender.send(action).is_ok());
    if sent {
        if let Some(proxy) = EVENT_LOOP_PROXY.get() {
            let _ = proxy.send_event(());
        }
    }
}

#[cfg(target_os = "macos")]
use popover::PopoverUi;
#[cfg(target_os = "macos")]
use settings_window::{SettingsSnapshot, SettingsWindow};

fn open_configuration_file() -> Result<(), String> {
    let path = config::path()?;
    if !path.exists() {
        let _ = config::load_or_create()?;
    }
    std::process::Command::new("open")
        .args(["-a", "TextEdit"])
        .arg(&path)
        .spawn()
        .map_err(|error| format!("could not open {}: {error}", path.display()))?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn show_message(title: &str, message: &str) {
    use objc2_app_kit::NSAlert;
    use objc2_foundation::{MainThreadMarker, NSString};

    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("{title}: {message}");
        return;
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(message));
    alert.addButtonWithTitle(&NSString::from_str("OK"));
    alert.runModal();
}

#[cfg(not(target_os = "macos"))]
fn show_message(title: &str, message: &str) {
    eprintln!("{title}: {message}");
}

/// One worker per data source. A bounded wake queue guarantees one follow-up
/// even during a slow read, without stacking requests on repeated clicks.
struct Monitors {
    dashboard: mpsc::SyncSender<()>,
    tokens: mpsc::SyncSender<()>,
    attention: mpsc::SyncSender<()>,
}

impl Monitors {
    fn start() -> Self {
        let dashboard = monitor(|_| {
            post_action(AppAction::Refreshing);
            let result = DashboardSnapshot::collect();
            let interval = Duration::from_secs(result.next_refresh_at() - result.generated_at);
            post_action(AppAction::DashboardUpdated(Box::new(result)));
            interval
        });
        let mut reader = gauge::activity::UsageReader::default();
        let mut last_tokens = None;
        let tokens = monitor(move |forced| {
            let stats = reader.collect(&providers());
            if changed(&mut last_tokens, &stats) || forced {
                post_action(AppAction::TokensUpdated(stats));
            }
            Duration::from_secs(15)
        });
        let mut last_attention = None;
        let attention = monitor(move |forced| {
            let attention = approvals::collect_attention();
            if changed(&mut last_attention, &attention) || forced {
                post_action(AppAction::AttentionUpdated(attention));
            }
            Duration::from_millis(500)
        });
        Self {
            dashboard,
            tokens,
            attention,
        }
    }

    fn check_activity(&self) {
        let _ = self.tokens.try_send(());
        let _ = self.attention.try_send(());
    }

    fn refresh(&self) {
        self.check_activity();
        let _ = self.dashboard.try_send(());
    }
}

fn changed(previous: &mut Option<Vec<u8>>, value: &impl serde::Serialize) -> bool {
    let current = serde_json::to_vec(value).unwrap_or_default();
    if previous.as_ref() == Some(&current) {
        return false;
    }
    *previous = Some(current);
    true
}

fn monitor(mut refresh: impl FnMut(bool) -> Duration + Send + 'static) -> mpsc::SyncSender<()> {
    let (wake, signal) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut forced = false;
        loop {
            forced = match signal.recv_timeout(refresh(forced)) {
                Ok(()) => true,
                Err(mpsc::RecvTimeoutError::Timeout) => false,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
        }
    });
    wake
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_includes_each_remaining_quota_and_nullable_reset_time() {
        let data = quota_json(
            &[Usage {
                name: "Claude",
                limits: vec![
                    gauge::Limit {
                        label: "5-hour".into(),
                        used_percent: 14.0,
                        resets_at: Some(1787830457),
                    },
                    gauge::Limit {
                        label: "Weekly".into(),
                        used_percent: 37.0,
                        resets_at: None,
                    },
                ],
            }],
            &["Cursor: offline".into()],
        );
        let data: serde_json::Value = serde_json::from_str(&data).unwrap();
        let limits = &data["providers"][0]["limits"];
        assert_eq!(limits[0]["remaining_percent"], 86);
        assert_eq!(limits[0]["resets_at"], 1787830457);
        assert_eq!(limits[1]["remaining_percent"], 63);
        assert_eq!(limits[1].get("resets_at"), Some(&serde_json::Value::Null));
        assert_eq!(data["errors"][0], "Cursor: offline");
    }

    #[test]
    fn menu_stays_clickable_with_all_providers_off_or_unavailable() {
        let mut dashboard = DashboardSnapshot {
            generated_at: 42,
            config: Default::default(),
            settings_error: None,
            usages: vec![],
            quota_errors: vec![],
        };
        assert_eq!(TraySnapshot::from_dashboard(&dashboard).title, "Gauge");
        dashboard.quota_errors.push("Codex: offline".into());
        assert_eq!(TraySnapshot::from_dashboard(&dashboard).title, "Gauge");
    }

    #[test]
    fn refresh_wakes_an_idle_worker_and_coalesces_overlapping_requests() {
        let (runs, results) = mpsc::channel();
        let (release, block) = mpsc::channel();
        let wake = monitor(move |forced| {
            runs.send(forced).unwrap();
            if !forced {
                block.recv().unwrap();
            }
            Duration::from_secs(60)
        });
        let wait = Duration::from_secs(2);
        assert!(!results.recv_timeout(wait).unwrap());
        wake.try_send(()).unwrap();
        assert!(matches!(
            wake.try_send(()),
            Err(mpsc::TrySendError::Full(()))
        ));
        release.send(()).unwrap();
        assert!(results.recv_timeout(wait).unwrap());
        wake.try_send(()).unwrap();
        assert!(results.recv_timeout(wait).unwrap());
        drop(wake);
        assert!(matches!(
            results.recv_timeout(wait),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }

    #[test]
    fn every_switch_survives_the_round_trip_through_a_control_tag() {
        for switch in Switch::ALL {
            assert!(Switch::from_tag(switch.tag()) == Some(switch));
        }
        assert!(Switch::from_tag(-1).is_none());
        assert!(Switch::from_tag(Switch::ALL.len() as isize).is_none());
    }
}
