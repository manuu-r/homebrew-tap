//! Shared controls for the menu bar and Activity. Only live permission hooks
//! offer a review, and the hook must still be waiting when the user confirms.

use objc2::{define_class, msg_send, sel, ClassType, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertSecondButtonReturn, NSApplication, NSButton, NSColor,
    NSControl, NSFont, NSLineBreakMode, NSModalPanelRunLoopMode, NSScrollView, NSTextAlignment,
    NSTextField, NSUserInterfaceItemIdentification, NSView,
};
use objc2_foundation::{MainThreadMarker, NSObject, NSPoint, NSRunLoop, NSSize, NSString, NSTimer};

use crate::canvas::{rect, FlippedView, MEDIUM, REGULAR};
use crate::{approvals, post_action, AppAction};

pub const ACTION_WIDTH: f64 = 72.0;
pub const ACTION_HEIGHT: f64 = 26.0;

// NSControl targets are weak. The class itself can receive both actions for
// the lifetime of the app, even as refreshes replace or reorder the rows.
define_class!(
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    struct GaugeReviewTarget;

    impl GaugeReviewTarget {
        #[unsafe(method(review:))]
        fn review(sender: &NSControl) {
            if let Some(id) = sender.identifier() {
                post_action(AppAction::Review(id.to_string()));
            }
        }

        #[unsafe(method(dismissReview:))]
        fn dismiss_review(sender: &NSControl) {
            if let Some(id) = sender.identifier() {
                post_action(AppAction::DismissReview(id.to_string()));
            }
        }

        #[unsafe(method(checkReview:))]
        fn check_review(timer: &NSTimer) {
            let Some(alert) = timer.userInfo().and_then(|info| info.downcast::<NSAlert>().ok()) else {
                return;
            };
            let Some(approve) = alert.buttons().lastObject() else {
                return;
            };
            if approve.identifier().is_some_and(|id| approvals::is_live(&id.to_string())) {
                return;
            }
            approve.setEnabled(false);
            // A nested modal can be on top of the review. Wait until this
            // exact alert is active before returning the Use agent response.
            let app = NSApplication::sharedApplication(MainThreadMarker::from(&*alert));
            if app.modalWindow().is_some_and(|window| std::ptr::eq(&*window, &*alert.window())) {
                timer.invalidate();
                app.stopModalWithCode(NSAlertFirstButtonReturn);
            }
        }
    }
);

pub fn request_button(view: &NSView, id: &str, live: bool, right: f64, y: f64) {
    let (title, action, tip) = if live {
        (
            "Review…",
            sel!(review:),
            "Review the full request before approving",
        )
    } else {
        (
            "Dismiss",
            sel!(dismissReview:),
            "Hide in Gauge without answering the agent",
        )
    };
    let button = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str(title),
            Some(GaugeReviewTarget::class().as_ref()),
            Some(action),
            MainThreadMarker::from(view),
        )
    };
    button.setIdentifier(Some(&NSString::from_str(id)));
    button.setBordered(false);
    button.setAlignment(NSTextAlignment::Right);
    button.setContentTintColor(Some(&NSColor::linkColor()));
    button.setFont(Some(&NSFont::systemFontOfSize_weight(12.0, MEDIUM)));
    button.setToolTip(Some(&NSString::from_str(tip)));
    button.setFrame(rect(right - ACTION_WIDTH, y, ACTION_WIDTH, ACTION_HEIGHT));
    view.addSubview(&button);
}

pub fn choose_hook_mode(enabled: bool) -> Option<bool> {
    let mtm = MainThreadMarker::new()?;
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(
        "How should Gauge handle agent requests?",
    ));
    let status = if enabled { "on" } else { "off" };
    alert.setInformativeText(&NSString::from_str(&format!(
        "Tray approvals are {status}.\n\nChoose Alerts only to see requests in Gauge and answer in the agent.\n\nChoose Tray approvals to review and approve a single action in Gauge. Supported requests can wait up to 25 seconds before returning to the agent."
    )));
    alert.addButtonWithTitle(&NSString::from_str("Alerts only"));
    alert.addButtonWithTitle(&NSString::from_str("Tray approvals"));
    alert.addButtonWithTitle(&NSString::from_str("Cancel"));
    let response = run_alert(&alert);
    if response == NSAlertFirstButtonReturn {
        Some(false)
    } else if response == NSAlertSecondButtonReturn {
        Some(true)
    } else {
        None
    }
}

// Both dialogs follow an explicit click, even if Gauge was in the background.
fn run_alert(alert: &NSAlert) -> isize {
    #[allow(deprecated)]
    NSApplication::sharedApplication(MainThreadMarker::from(alert)).activateIgnoringOtherApps(true);
    alert.runModal()
}

pub fn confirm_review(provider: &str, details: &str, id: &str) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(&format!("Review {provider} request")));
    alert.setInformativeText(&NSString::from_str(
        "Check the full action below. Approval applies only to this request. This window closes when the agent stops waiting.",
    ));
    // Return must always hand the decision back to the agent.
    alert.addButtonWithTitle(&NSString::from_str("Use agent"));
    let approve = alert.addButtonWithTitle(&NSString::from_str("Approve once"));
    approve.setIdentifier(Some(&NSString::from_str(id)));

    let scroll =
        NSScrollView::initWithFrame(NSScrollView::alloc(mtm), rect(0.0, 0.0, 500.0, 240.0));
    scroll.setHasVerticalScroller(true);
    let width = scroll.contentSize().width;
    let document = FlippedView::new(width, mtm);
    let field = NSTextField::wrappingLabelWithString(&NSString::from_str(details), mtm);
    field.setFont(Some(&NSFont::monospacedSystemFontOfSize_weight(
        12.0, REGULAR,
    )));
    field.setSelectable(true);
    field.setLineBreakMode(NSLineBreakMode::ByCharWrapping);
    field.setMaximumNumberOfLines(0);
    field.setPreferredMaxLayoutWidth(width - 24.0);
    let fitting: NSSize = unsafe { msg_send![&field, fittingSize] };
    let height = fitting.height.ceil();
    field.setFrame(rect(12.0, 10.0, width - 24.0, height));
    document.setFrameSize(NSSize::new(width, height + 20.0));
    document.addSubview(&field);
    scroll.setDocumentView(Some(&document));
    document.scrollPoint(NSPoint::new(0.0, 0.0));
    alert.setAccessoryView(Some(&scroll));
    if !approvals::is_live(id) {
        return false;
    }
    // runModal handles its own events. Check the socket in that same mode,
    // since the normal Gauge event loop cannot process disconnects here.
    // SAFETY: checkReview: takes an NSTimer, whose userInfo holds this alert.
    // The timer is scheduled and invalidated only on AppKit's main thread.
    let timer = unsafe {
        let timer = NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
            0.25,
            GaugeReviewTarget::class().as_ref(),
            sel!(checkReview:),
            Some(&alert),
            true,
        );
        NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSModalPanelRunLoopMode);
        timer
    };
    let response = run_alert(&alert);
    timer.invalidate();
    response == NSAlertSecondButtonReturn && approve.isEnabled() && approvals::is_live(id)
}
