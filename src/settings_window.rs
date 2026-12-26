//! Native usage preferences. Switches and refresh changes apply immediately.

use objc2::{define_class, msg_send, rc::Retained, runtime::AnyObject, sel, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSBackingStoreType, NSButton, NSColor, NSControl, NSFont, NSPopUpButton,
    NSScreen, NSSwitch, NSTextAlignment, NSView, NSWindow, NSWindowStyleMask,
};
use objc2_foundation::{MainThreadMarker, NSObject, NSObjectProtocol, NSPoint, NSSize, NSString};

use gauge::config::{Config, REFRESH_CHOICES};

use crate::{
    canvas::{self, rect, FlippedView, REGULAR, SEMIBOLD},
    post_action, AppAction, Switch,
};

const WIDTH: f64 = 388.0;
const LEFT: f64 = 20.0;
const CONTENT: f64 = WIDTH - (LEFT * 2.0);
const ROW: f64 = 32.0;
const CONTROL_WIDTH: f64 = 172.0;

pub struct SettingsSnapshot {
    pub config: Config,
    pub open_at_login: bool,
}

define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    struct SettingsTarget;

    unsafe impl NSObjectProtocol for SettingsTarget {}

    impl SettingsTarget {
        #[unsafe(method(toggle:))]
        fn toggle(&self, sender: &NSControl) {
            let Some(switch) = Switch::from_tag(sender.tag()) else {
                return;
            };
            let state: isize = unsafe { msg_send![sender, state] };
            post_action(AppAction::SetSwitch(switch, state != 0));
        }

        #[unsafe(method(chooseRefresh:))]
        fn choose_refresh(&self, sender: &NSControl) {
            let index: isize = unsafe { msg_send![sender, indexOfSelectedItem] };
            if let Some(seconds) = usize::try_from(index).ok().and_then(|index| REFRESH_CHOICES.get(index)) {
                post_action(AppAction::SetRefreshSeconds(*seconds));
            }
        }

        #[unsafe(method(installHooks:))]
        fn install_hooks(&self, _: &AnyObject) {
            post_action(AppAction::InstallHooks);
        }

        #[unsafe(method(openConfigurationFile:))]
        fn open_configuration_file(&self, _: &AnyObject) {
            post_action(AppAction::OpenConfigurationFile);
        }
    }
);

impl SettingsTarget {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm);
        unsafe { msg_send![this, init] }
    }
}

pub struct SettingsWindow {
    window: Retained<NSWindow>,
    // NSControl keeps its target weak, so the window owns it.
    target: Retained<SettingsTarget>,
}

impl SettingsWindow {
    pub fn new(snapshot: &SettingsSnapshot) -> Self {
        let mtm = MainThreadMarker::new().expect("settings must be built on the main thread");
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect(0.0, 0.0, WIDTH, 100.0),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        window.setTitle(&NSString::from_str("Gauge Settings"));
        // The tray owns this window for the life of the process.
        unsafe { window.setReleasedWhenClosed(false) };
        let this = Self {
            window,
            target: SettingsTarget::new(mtm),
        };
        this.render(snapshot);
        this
    }

    /// `center()` uses whichever screen happens to hold the key window, which
    /// for a menu-bar utility is nothing in particular. Settings belongs on the
    /// display the menu bar is on — the one the user just clicked.
    fn place_on_menu_bar_screen(&self, mtm: MainThreadMarker) {
        let Some(screen) = NSScreen::screens(mtm).firstObject() else {
            self.window.center();
            return;
        };
        let visible = screen.visibleFrame();
        let size = self.window.frame().size;
        let origin = NSPoint::new(
            visible.origin.x + (visible.size.width - size.width) / 2.0,
            visible.origin.y + (visible.size.height - size.height) * 0.66,
        );
        self.window.setFrameOrigin(origin);
    }

    /// Rebuild the whole window from the snapshot. Settings has a handful of
    /// controls, so replacing the content is simpler than tracking each one and
    /// guarantees the window agrees with what was saved.
    pub fn render(&self, snapshot: &SettingsSnapshot) {
        let mtm = MainThreadMarker::new().expect("settings must be rendered on the main thread");
        let view = FlippedView::new(WIDTH, mtm);
        let height = populate(&view, &self.target, snapshot, mtm);
        view.setFrameSize(NSSize::new(WIDTH, height));
        self.window.setContentSize(NSSize::new(WIDTH, height));
        self.window.setContentView(Some(&view));
    }

    #[allow(deprecated)]
    pub fn show(&self, snapshot: &SettingsSnapshot) {
        let mtm = MainThreadMarker::new().expect("settings must be shown on the main thread");
        let first_time = !self.window.isVisible();
        self.render(snapshot);
        if first_time {
            self.place_on_menu_bar_screen(mtm);
        }
        // A menu-bar utility is not the active app when it is asked for its
        // settings, and macOS may refuse the activation request outright.
        // Ordering the window front regardless is what guarantees that asking
        // for Settings actually shows Settings.
        NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
        self.window.makeKeyAndOrderFront(None);
        self.window.orderFrontRegardless();
    }

    pub fn is_visible(&self) -> bool {
        self.window.isVisible()
    }
}

fn populate(
    view: &NSView,
    target: &SettingsTarget,
    snapshot: &SettingsSnapshot,
    mtm: MainThreadMarker,
) -> f64 {
    let config = &snapshot.config;
    let mut y = 16.0;

    header(view, "Updates", y);
    y += 23.0;
    refresh_row(view, target, config.refresh_seconds, y, mtm);
    y += ROW;
    label(view, "Open at login", LEFT, y);
    switch(
        view,
        target,
        Switch::OpenAtLogin,
        snapshot.open_at_login,
        y,
        mtm,
    );
    y += ROW + 13.0;

    header(view, "Providers", y);
    y += 23.0;
    for (name, provider, on) in [
        ("Codex", Switch::Codex, config.providers.codex),
        ("Claude", Switch::Claude, config.providers.claude),
        ("Cursor", Switch::Cursor, config.providers.cursor),
    ] {
        canvas::fill(
            view,
            rect(LEFT + 2.0, y + 12.0, 8.0, 8.0),
            4.0,
            &canvas::provider_color(name),
        );
        label(view, name, LEFT + 18.0, y);
        switch(view, target, provider, on, y, mtm);
        y += ROW;
    }

    y += 14.0;
    canvas::separator(view, LEFT, y, CONTENT);
    y += 14.0;
    let secondary = NSColor::secondaryLabelColor();
    header(view, "Alerts and approvals", y);
    canvas::text(
        view,
        "Codex and Claude",
        LEFT,
        y + 18.0,
        CONTENT - CONTROL_WIDTH,
        11.0,
        REGULAR,
        &secondary,
    );
    let hooks = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str("Manage agent hooks…"),
            Some(target),
            Some(sel!(installHooks:)),
            mtm,
        )
    };
    hooks.setFrame(rect(
        LEFT + CONTENT - CONTROL_WIDTH,
        y + 2.0,
        CONTROL_WIDTH,
        30.0,
    ));
    view.addSubview(&hooks);
    y += 54.0;

    canvas::text(
        view,
        &format!("Gauge {}", env!("CARGO_PKG_VERSION")),
        LEFT,
        y,
        CONTENT - CONTROL_WIDTH,
        11.0,
        REGULAR,
        &secondary,
    );
    let file = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str("Configuration file…"),
            Some(target),
            Some(sel!(openConfigurationFile:)),
            mtm,
        )
    };
    file.setBordered(false);
    file.setFont(Some(&NSFont::systemFontOfSize_weight(11.0, REGULAR)));
    file.setContentTintColor(Some(&secondary));
    file.setAlignment(NSTextAlignment::Right);
    file.setFrame(rect(
        LEFT + CONTENT - CONTROL_WIDTH,
        y - 2.0,
        CONTROL_WIDTH,
        20.0,
    ));
    view.addSubview(&file);
    y + 32.0
}

fn header(view: &NSView, title: &str, y: f64) {
    canvas::text(
        view,
        title,
        LEFT,
        y,
        CONTENT - CONTROL_WIDTH,
        12.0,
        SEMIBOLD,
        &NSColor::labelColor(),
    );
}

fn label(view: &NSView, title: &str, x: f64, y: f64) {
    canvas::text(
        view,
        title,
        x,
        y + 7.0,
        CONTENT - CONTROL_WIDTH,
        13.0,
        REGULAR,
        &NSColor::labelColor(),
    );
}

fn switch(
    view: &NSView,
    target: &SettingsTarget,
    switch: Switch,
    on: bool,
    y: f64,
    mtm: MainThreadMarker,
) {
    let control = NSSwitch::initWithFrame(
        NSSwitch::alloc(mtm),
        rect(LEFT + CONTENT - 54.0, y + 5.0, 54.0, 22.0),
    );
    let state: isize = if on { 1 } else { 0 };
    unsafe {
        let _: () = msg_send![&control, setState: state];
        control.setTarget(Some(target));
        control.setAction(Some(sel!(toggle:)));
    }
    control.setTag(switch.tag());
    view.addSubview(&control);
}

fn refresh_row(
    view: &NSView,
    target: &SettingsTarget,
    refresh_seconds: u64,
    y: f64,
    mtm: MainThreadMarker,
) {
    label(view, "Refresh", LEFT, y);
    let popup = NSPopUpButton::initWithFrame_pullsDown(
        NSPopUpButton::alloc(mtm),
        rect(LEFT + CONTENT - CONTROL_WIDTH, y + 3.0, CONTROL_WIDTH, 26.0),
        false,
    );
    for seconds in REFRESH_CHOICES {
        popup.addItemWithTitle(&NSString::from_str(&interval_title(seconds)));
    }
    // A custom interval in config.json should display the actual refresh rate.
    let current = refresh_seconds.clamp(30, 3_600);
    let selected = REFRESH_CHOICES
        .iter()
        .position(|seconds| *seconds == current)
        .unwrap_or_else(|| {
            popup.addItemWithTitle(&NSString::from_str(&interval_title(current)));
            REFRESH_CHOICES.len()
        });
    popup.selectItemAtIndex(selected as isize);
    unsafe {
        popup.setTarget(Some(target));
        popup.setAction(Some(sel!(chooseRefresh:)));
    }
    view.addSubview(&popup);
}

fn interval_title(seconds: u64) -> String {
    match seconds {
        60 => "Every minute".into(),
        3_600 => "Every hour".into(),
        seconds if seconds.is_multiple_of(60) => format!("Every {} minutes", seconds / 60),
        _ => format!("Every {seconds} seconds"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_every_refresh_choice_in_plain_words() {
        assert_eq!(
            REFRESH_CHOICES.map(interval_title),
            [
                "Every minute",
                "Every 2 minutes",
                "Every 5 minutes",
                "Every 15 minutes"
            ]
        );
        assert_eq!(interval_title(90), "Every 90 seconds");
        assert_eq!(interval_title(3_600), "Every hour");
    }
}
