//! The menu-bar popover: remaining quota, reset times, and token totals.
//!
//! Content is laid out top-down in a flipped view, so the panel measures itself
//! as it is built. There is no separate height formula to drift out of sync.

use std::cell::{Cell, RefCell};

use objc2::{define_class, msg_send, rc::Retained, runtime::AnyObject, sel, MainThreadOnly};
use objc2_app_kit::{
    NSButton, NSColor, NSImage, NSImageSymbolConfiguration, NSPopover, NSPopoverBehavior, NSScreen,
    NSScrollView, NSTextAlignment, NSTextField, NSViewController,
};
use objc2_foundation::{
    MainThreadMarker, NSObject, NSObjectProtocol, NSPoint, NSRect, NSRectEdge, NSSize, NSString,
};
use tray_icon::TrayIcon;

use gauge::{activity::compact, now_seconds, reset_clock, reset_label, Meter};

use crate::{
    approvals,
    canvas::{self, FlippedView, MEDIUM, REGULAR, SEMIBOLD},
    post_action, review_ui, AppAction, TraySnapshot,
};

const WIDTH: f64 = 392.0;
const PAD: f64 = 18.0;
const CONTENT: f64 = WIDTH - PAD * 2.0;
const SECTION_GAP: f64 = 14.0;
const METER_WIDTH: f64 = 204.0;
const RESET_X: f64 = PAD + METER_WIDTH + 16.0;
const RESET_WIDTH: f64 = WIDTH - PAD - RESET_X;
const TOKEN_COLUMN: f64 = 76.0;
const MAX_REQUESTS: usize = 3;
define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    struct PopoverTarget;

    unsafe impl NSObjectProtocol for PopoverTarget {}

    impl PopoverTarget {
        #[unsafe(method(activity:))]
        fn activity(&self, _: &AnyObject) {
            post_action(AppAction::Activity);
        }

        #[unsafe(method(refresh:))]
        fn refresh(&self, _: &AnyObject) {
            post_action(AppAction::Refresh);
        }

        #[unsafe(method(settings:))]
        fn settings(&self, _: &AnyObject) {
            post_action(AppAction::Settings);
        }

        #[unsafe(method(quit:))]
        fn quit(&self, _: &AnyObject) {
            post_action(AppAction::Quit);
        }
    }
);

impl PopoverTarget {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm);
        unsafe { msg_send![this, init] }
    }
}

pub struct PopoverUi {
    popover: Retained<NSPopover>,
    scroll: RefCell<Option<Retained<NSScrollView>>>,
    // NSControl keeps its target weak, so own it alongside the popover.
    target: Retained<PopoverTarget>,
}

impl PopoverUi {
    pub fn new() -> Self {
        let mtm = MainThreadMarker::new().expect("popover must be built on the main thread");
        let popover = NSPopover::new(mtm);
        // This lets a click update the content without AppKit dismissing the
        // dashboard, while the menu-bar icon remains the explicit toggle.
        popover.setBehavior(NSPopoverBehavior::ApplicationDefined);
        Self {
            popover,
            scroll: RefCell::new(None),
            target: PopoverTarget::new(mtm),
        }
    }

    pub fn toggle(&self, tray: &TrayIcon, snapshot: &TraySnapshot) {
        if self.popover.isShown() {
            self.popover.close();
            return;
        }
        // A new opening starts with quota and any pending agent review.
        self.scroll.borrow_mut().take();
        self.redraw(snapshot);
        let mtm = MainThreadMarker::new().expect("tray clicks arrive on the main thread");
        let status_item = tray.ns_status_item().expect("macOS tray status item");
        let button = status_item.button(mtm).expect("macOS tray status button");
        self.popover.showRelativeToRect_ofView_preferredEdge(
            button.bounds(),
            &button,
            NSRectEdge::MinY,
        );
    }

    pub fn is_shown(&self) -> bool {
        self.popover.isShown()
    }

    pub fn dismiss(&self) {
        if self.popover.isShown() {
            // Finish closing before presenting a new window or modal.
            self.popover.setAnimates(false);
            self.popover.close();
            self.popover.setAnimates(true);
        }
    }

    pub fn render(&self, snapshot: &TraySnapshot) {
        // Opening always takes a fresh snapshot, so skip hidden updates.
        if self.popover.isShown() {
            self.redraw(snapshot);
        }
    }

    fn redraw(&self, snapshot: &TraySnapshot) {
        let mtm = MainThreadMarker::new().expect("popover must be rendered on the main thread");
        // Replacing visible popover content normally cross-fades the old and
        // new layouts, which looked like a flickering expand effect.
        let suppress_transition = self.popover.isShown();
        if suppress_transition {
            self.popover.setAnimates(false);
        }

        let panel = Panel::new(&self.target, mtm);
        panel.build(snapshot);
        let height = panel.finish();

        let visible_height = height.min(
            NSScreen::mainScreen(mtm)
                .map(|screen| screen.visibleFrame().size.height - 80.0)
                .unwrap_or(640.0),
        );
        // In a flipped document the scroll origin is the distance from the top,
        // so a refresh keeps the reader where they were.
        let scrolled = self
            .scroll
            .borrow()
            .as_ref()
            .map(|old| old.documentVisibleRect().origin.y)
            .unwrap_or(0.0);
        let scroll = NSScrollView::initWithFrame(
            NSScrollView::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(WIDTH, visible_height)),
        );
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(height > visible_height);
        scroll.setDocumentView(Some(&panel.view));
        panel.view.scrollPoint(NSPoint::new(
            0.0,
            scrolled.min(height - visible_height).max(0.0),
        ));

        let controller = NSViewController::new(mtm);
        controller.setView(&scroll);
        *self.scroll.borrow_mut() = Some(scroll);
        self.popover.setContentViewController(Some(&controller));
        // Setting a view controller can reset the popover to its previous
        // content size, so apply the final size afterwards.
        self.popover
            .setContentSize(NSSize::new(WIDTH, visible_height));
        if suppress_transition {
            self.popover.setAnimates(true);
        }
    }
}

/// A single top-down pass over the content. `y` is the distance from the top
/// of the panel to the next free line.
struct Panel<'a> {
    view: Retained<FlippedView>,
    target: &'a PopoverTarget,
    y: Cell<f64>,
    mtm: MainThreadMarker,
}

impl<'a> Panel<'a> {
    fn new(target: &'a PopoverTarget, mtm: MainThreadMarker) -> Self {
        Self {
            view: FlippedView::new(WIDTH, mtm),
            target,
            y: Cell::new(14.0),
            mtm,
        }
    }

    fn finish(&self) -> f64 {
        let height = self.y.get() + 12.0;
        self.view.setFrameSize(NSSize::new(WIDTH, height));
        height
    }

    fn advance(&self, by: f64) {
        self.y.set(self.y.get() + by);
    }

    fn build(&self, snapshot: &TraySnapshot) {
        self.header(snapshot);
        self.attention(snapshot);
        self.quota(snapshot);
        if !snapshot.monitoring.ready
            || !snapshot.monitoring.tokens.providers.is_empty()
            || !snapshot.meters.is_empty()
            || !snapshot.quota_errors.is_empty()
        {
            self.separator();
            self.tokens(snapshot);
        }
    }

    // ------------------------------------------------------------ sections --

    fn header(&self, snapshot: &TraySnapshot) {
        let y = self.y.get();
        self.text(
            "Gauge",
            PAD,
            y,
            120.0,
            13.0,
            SEMIBOLD,
            &NSColor::labelColor(),
        );
        self.text(
            &refresh_label(
                snapshot.refreshing,
                snapshot.meters.is_empty() && !snapshot.quota_errors.is_empty(),
                snapshot.updated_at,
                now_seconds(),
            ),
            PAD,
            y + 17.0,
            220.0,
            11.0,
            REGULAR,
            &NSColor::secondaryLabelColor(),
        );
        let icons = [
            ("power", "Quit Gauge", sel!(quit:)),
            ("gearshape", "Settings", sel!(settings:)),
            ("arrow.clockwise", "Refresh now", sel!(refresh:)),
        ];
        for (index, (symbol, tip, action)) in icons.into_iter().enumerate() {
            let x = WIDTH - PAD - 22.0 - index as f64 * 28.0;
            self.icon(
                symbol,
                tip,
                x,
                y + 4.0,
                22.0,
                14.0,
                action,
                &NSColor::secondaryLabelColor(),
            );
        }
        self.advance(34.0 + SECTION_GAP);
        self.separator();
    }

    fn attention(&self, snapshot: &TraySnapshot) {
        let requests = &snapshot.monitoring.attention.requests;
        if requests.is_empty() {
            return;
        }

        let shown = requests.len().min(MAX_REQUESTS);
        let top = self.y.get();
        let height = 30.0 + shown as f64 * 36.0 + if requests.len() > shown { 18.0 } else { 0.0 };
        let orange = NSColor::systemOrangeColor();
        self.fill(
            PAD - 6.0,
            top,
            CONTENT + 12.0,
            height,
            9.0,
            &orange.colorWithAlphaComponent(0.13),
        );

        self.dot(PAD + 2.0, top + 11.0, &orange);
        let title = match requests.len() {
            1 => "An agent needs you".to_string(),
            count => format!("{count} requests need you"),
        };
        self.text(
            &title,
            PAD + 14.0,
            top + 6.0,
            CONTENT - 60.0,
            12.0,
            SEMIBOLD,
            &NSColor::labelColor(),
        );
        self.text(
            "Open ›",
            WIDTH - PAD - 60.0,
            top + 7.0,
            58.0,
            11.0,
            MEDIUM,
            &orange,
        )
        .setAlignment(NSTextAlignment::Right);

        self.overlay(
            PAD - 6.0,
            top,
            CONTENT + 12.0,
            28.0,
            sel!(activity:),
            "Show everything that needs you",
        );

        let mut y = top + 28.0;
        let message_width = CONTENT - 14.0 - review_ui::ACTION_WIDTH - 4.0;
        for request in requests.iter().take(shown) {
            let project = std::path::Path::new(&request.project)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("Session");
            self.text(
                &format!("{} · {project}", request.provider),
                PAD + 14.0,
                y,
                message_width,
                11.0,
                REGULAR,
                &NSColor::secondaryLabelColor(),
            );
            self.text(
                &request.message,
                PAD + 14.0,
                y + 15.0,
                message_width,
                12.0,
                REGULAR,
                &NSColor::labelColor(),
            );
            review_ui::request_button(
                &self.view,
                &request.id,
                approvals::is_live(&request.id),
                WIDTH - PAD,
                y + 2.0,
            );
            y += 36.0;
        }
        if requests.len() > shown {
            self.text(
                &format!("and {} more", requests.len() - shown),
                PAD + 14.0,
                y - 2.0,
                CONTENT,
                11.0,
                REGULAR,
                &NSColor::secondaryLabelColor(),
            );
        }
        // Leave each request button outside the Activity click target.
        self.overlay(
            PAD - 6.0,
            top + 28.0,
            CONTENT + 6.0 - review_ui::ACTION_WIDTH,
            height - 28.0,
            sel!(activity:),
            "Show everything that needs you",
        );
        self.advance(height + SECTION_GAP);
    }

    fn quota(&self, snapshot: &TraySnapshot) {
        let now = now_seconds();
        for group in &snapshot.meters {
            let provider = group.provider.split_whitespace().next().unwrap_or_default();
            let tint = canvas::provider_color(provider);
            let top = self.y.get();
            self.dot(PAD + 2.0, top + 5.0, &tint);
            self.text(
                &group.provider,
                PAD + 14.0,
                top,
                CONTENT - 78.0,
                13.0,
                SEMIBOLD,
                &NSColor::labelColor(),
            );
            self.text(
                "Resets",
                RESET_X,
                top + 1.0,
                RESET_WIDTH,
                11.0,
                MEDIUM,
                &NSColor::secondaryLabelColor(),
            )
            .setAlignment(NSTextAlignment::Right);
            self.advance(24.0);
            for meter in &group.meters {
                self.meter(meter, now, &tint);
            }
            self.advance(4.0);
        }

        let mut messages = Vec::new();
        if snapshot.settings_error {
            messages.push("Couldn’t read settings. Using defaults.".into());
        }
        if snapshot.updated_at != 0 {
            messages.extend(snapshot.quota_errors.iter().map(|error| quota_issue(error)));
        }
        if snapshot.meters.is_empty() && messages.is_empty() {
            messages.push(
                if snapshot.refreshing {
                    "Checking quotas…"
                } else {
                    "Enable a provider in Settings to see your usage."
                }
                .into(),
            );
        }
        if !messages.is_empty() {
            let h = canvas::paragraph(
                &self.view,
                &messages.join("  ·  "),
                PAD,
                self.y.get(),
                CONTENT,
                12.0,
                &NSColor::secondaryLabelColor(),
            );
            self.advance(h + SECTION_GAP);
        }
    }

    fn tokens(&self, snapshot: &TraySnapshot) {
        let monitoring = &snapshot.monitoring;
        let top = self.y.get();
        self.text(
            "Tokens",
            PAD,
            top,
            120.0,
            13.0,
            SEMIBOLD,
            &NSColor::labelColor(),
        );
        self.advance(22.0);
        self.text(
            "History ›",
            WIDTH - PAD - 80.0,
            top,
            80.0,
            11.0,
            MEDIUM,
            &NSColor::controlAccentColor(),
        )
        .setAlignment(NSTextAlignment::Right);
        self.overlay(
            WIDTH - PAD - 80.0,
            top - 2.0,
            80.0,
            18.0,
            sel!(activity:),
            "Usage history and breakdown",
        );

        let rows = &monitoring.tokens.providers;
        if !monitoring.ready || rows.is_empty() {
            let message = if monitoring.ready {
                "Enable Codex or Claude in Settings to see token history."
            } else {
                "Reading session history…"
            };
            self.text(
                message,
                PAD,
                self.y.get(),
                CONTENT,
                12.0,
                REGULAR,
                &NSColor::secondaryLabelColor(),
            );
            self.advance(20.0);
            return;
        }

        let columns = ["Today", "Week", "Month"];
        let y = self.y.get();
        for (index, column) in columns.iter().enumerate() {
            self.number(
                column,
                token_column_x(index),
                y,
                11.0,
                REGULAR,
                &NSColor::secondaryLabelColor(),
            );
        }
        self.advance(17.0);
        for provider in rows {
            let y = self.y.get();
            self.dot(
                PAD + 2.0,
                y + 5.0,
                &canvas::provider_color(&provider.provider),
            );
            self.text(
                &provider.provider,
                PAD + 14.0,
                y,
                90.0,
                12.0,
                REGULAR,
                &NSColor::labelColor(),
            );
            let values = [&provider.today, &provider.week, &provider.month];
            for (index, period) in values.iter().enumerate() {
                self.number(
                    &compact(period.tokens.total()),
                    token_column_x(index),
                    y,
                    12.0,
                    MEDIUM,
                    &NSColor::labelColor(),
                )
                .setToolTip(Some(&NSString::from_str(&format!(
                    "{} tokens",
                    canvas::group_digits(period.tokens.total())
                ))));
            }
            self.advance(21.0);
        }
    }

    fn meter(&self, meter: &Meter, now: u64, tint: &NSColor) {
        let y = self.y.get();
        let remaining = meter.remaining_percent;
        let secondary = NSColor::secondaryLabelColor();
        self.text(
            &meter.label,
            PAD,
            y,
            METER_WIDTH - 66.0,
            12.0,
            REGULAR,
            &NSColor::labelColor(),
        );
        let percent_color = if remaining <= 10 {
            NSColor::systemRedColor()
        } else {
            NSColor::labelColor()
        };
        canvas::number(
            &self.view,
            &format!("{remaining}% left"),
            PAD + METER_WIDTH - 66.0,
            y,
            66.0,
            12.0,
            MEDIUM,
            &percent_color,
        );
        self.fill(
            PAD + 2.0,
            y + 22.0,
            METER_WIDTH - 4.0,
            5.0,
            2.5,
            &NSColor::quaternaryLabelColor(),
        );
        if remaining > 0 {
            let width = (METER_WIDTH - 4.0) * remaining.min(100) as f64 / 100.0;
            self.fill(
                PAD + 2.0,
                y + 22.0,
                width.max(4.0),
                5.0,
                2.5,
                if remaining <= 10 {
                    &percent_color
                } else {
                    tint
                },
            );
        }
        let countdown = reset_label(meter.resets_at, now);
        let clock = reset_clock(meter.resets_at, now);
        if countdown.is_empty() {
            self.text(
                &clock,
                RESET_X,
                y + 6.0,
                RESET_WIDTH,
                11.0,
                REGULAR,
                &secondary,
            )
            .setAlignment(NSTextAlignment::Right);
        } else {
            canvas::number(
                &self.view,
                &clock,
                RESET_X,
                y,
                RESET_WIDTH,
                12.0,
                REGULAR,
                &NSColor::labelColor(),
            );
            canvas::number(
                &self.view,
                &countdown,
                RESET_X,
                y + 16.0,
                RESET_WIDTH,
                11.0,
                REGULAR,
                &secondary,
            );
        }
        self.advance(40.0);
    }

    fn separator(&self) {
        canvas::separator(&self.view, PAD, self.y.get(), CONTENT);
        self.advance(1.0 + SECTION_GAP - 2.0);
    }

    #[allow(clippy::too_many_arguments)]
    fn text(
        &self,
        text: &str,
        x: f64,
        y: f64,
        width: f64,
        size: f64,
        weight: f64,
        color: &NSColor,
    ) -> Retained<NSTextField> {
        canvas::text(&self.view, text, x, y, width, size, weight, color)
    }

    fn number(
        &self,
        text: &str,
        x: f64,
        y: f64,
        size: f64,
        weight: f64,
        color: &NSColor,
    ) -> Retained<NSTextField> {
        canvas::number(&self.view, text, x, y, TOKEN_COLUMN, size, weight, color)
    }

    fn fill(&self, x: f64, y: f64, width: f64, height: f64, radius: f64, color: &NSColor) {
        canvas::fill(&self.view, canvas::rect(x, y, width, height), radius, color);
    }

    fn dot(&self, x: f64, y: f64, color: &NSColor) {
        self.fill(x, y, 7.0, 7.0, 3.5, color);
    }

    #[allow(clippy::too_many_arguments)]
    fn icon(
        &self,
        name: &str,
        tip: &str,
        x: f64,
        y: f64,
        size: f64,
        point_size: f64,
        action: objc2::runtime::Sel,
        color: &NSColor,
    ) {
        let Some(image) = symbol_image(name, point_size) else {
            return;
        };
        let button = unsafe {
            NSButton::buttonWithImage_target_action(
                &image,
                Some(self.target),
                Some(action),
                self.mtm,
            )
        };
        button.setBordered(false);
        button.setContentTintColor(Some(color));
        button.setToolTip(Some(&NSString::from_str(tip)));
        button.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(size, size)));
        self.view.addSubview(&button);
    }

    fn overlay(
        &self,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
        action: objc2::runtime::Sel,
        tip: &str,
    ) {
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(""),
                Some(self.target),
                Some(action),
                self.mtm,
            )
        };
        button.setBordered(false);
        button.setTransparent(true);
        button.setToolTip(Some(&NSString::from_str(tip)));
        button.setFrame(NSRect::new(NSPoint::new(x, y), NSSize::new(width, height)));
        self.view.addSubview(&button);
    }
}

fn token_column_x(index: usize) -> f64 {
    WIDTH - PAD - (3 - index) as f64 * TOKEN_COLUMN
}

fn symbol_image(name: &str, point_size: f64) -> Option<Retained<NSImage>> {
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        None,
    )?;
    let configuration =
        NSImageSymbolConfiguration::configurationWithPointSize_weight(point_size, REGULAR);
    image.imageWithSymbolConfiguration(&configuration)
}

fn quota_issue(error: &str) -> String {
    // Keep raw provider errors out of the popover.
    let (provider, reason) = error.split_once(':').unwrap_or(("Quota", error));
    let reason = reason.to_ascii_lowercase();
    if reason.contains("codex cli not found") {
        return "Install the Codex CLI".into();
    }
    if provider == "Claude" && reason.contains("start `claude`") {
        return "Open Claude Code to refresh sign-in".into();
    }
    if ["sign in", "signed in", "expired"]
        .iter()
        .any(|phrase| reason.contains(phrase))
    {
        format!("Sign in to {provider}")
    } else if reason.contains("timed out") || reason.contains("in time") {
        format!("{provider} timed out")
    } else {
        format!("{provider} unavailable")
    }
}

fn refresh_label(refreshing: bool, all_failed: bool, updated_at: u64, now: u64) -> String {
    if refreshing {
        return "Refreshing…".into();
    }
    let updated = updated_label(updated_at, now);
    if all_failed {
        updated.replacen("Updated", "Checked", 1)
    } else {
        updated
    }
}

fn updated_label(updated_at: u64, now: u64) -> String {
    match now.saturating_sub(updated_at) {
        0..=59 => "Updated just now".into(),
        seconds @ 60..=3_599 => format!("Updated {} min ago", seconds / 60),
        seconds => format!("Updated {} h ago", seconds / 3_600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_state_takes_priority_over_stale_timestamps() {
        assert_eq!(refresh_label(true, true, 100, 130), "Refreshing…");
        assert_eq!(refresh_label(false, true, 100, 130), "Checked just now");
        assert_eq!(refresh_label(false, false, 100, 130), "Updated just now");
        assert_eq!(
            quota_issue("Cursor: Cursor is not signed in"),
            "Sign in to Cursor"
        );
        assert_eq!(quota_issue("Claude: /private/path"), "Claude unavailable");
        assert_eq!(
            quota_issue("Claude: OAuth token expired; start `claude` once"),
            "Open Claude Code to refresh sign-in"
        );
        assert_eq!(
            quota_issue("Codex: codex did not answer in time"),
            "Codex timed out"
        );
    }

    #[test]
    fn says_how_fresh_the_numbers_are() {
        assert_eq!(updated_label(100, 130), "Updated just now");
        assert_eq!(updated_label(0, 600), "Updated 10 min ago");
        assert_eq!(updated_label(0, 7_300), "Updated 2 h ago");
    }

    #[test]
    fn token_columns_end_at_the_right_margin() {
        assert_eq!(token_column_x(2) + TOKEN_COLUMN, WIDTH - PAD);
    }
}
