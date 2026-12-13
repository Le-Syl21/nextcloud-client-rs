// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! macOS user notifications through `UNUserNotificationCenter`, as
//! upstream's `systray_mac_usernotifications.mm`: the authorization asked
//! for alerts and sounds, a delegate that shows the banner even while the
//! app is active, and the "GENERAL" notification. The notification center
//! only serves an app bundle with a bundle identifier (`nc-client.app`);
//! [`available`] says whether this process is one.

use std::sync::Once;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, define_class, msg_send};
use objc2_foundation::{NSBundle, NSError, NSString, ns_string};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
    UNNotificationPresentationOptions, UNNotificationRequest, UNNotificationSound,
    UNTimeIntervalNotificationTrigger, UNUserNotificationCenter, UNUserNotificationCenterDelegate,
};

const LOG: &str = "nextcloud.gui.systray.usernotifications";

/// Whether the notification center can be used: `currentNotificationCenter`
/// raises an exception ("bundleProxyForCurrentProcess is nil") in a process
/// that is not an app bundle: a bare binary run from a terminal, or a test,
/// which may still get a bundle identifier. Both an `.app` main bundle and
/// an identifier are needed.
pub fn available() -> bool {
    let bundle = NSBundle::mainBundle();
    bundle.bundleIdentifier().is_some() && bundle.bundlePath().to_string().ends_with(".app")
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the class
    // implements no `dealloc`.
    #[unsafe(super(NSObject))]
    #[name = "NcClientNotificationCenterDelegate"]
    struct NotificationCenterDelegate;

    // SAFETY: NSObjectProtocol has no safety requirements.
    unsafe impl NSObjectProtocol for NotificationCenterDelegate {}

    // SAFETY: the method below has the signature the protocol declares.
    unsafe impl UNUserNotificationCenterDelegate for NotificationCenterDelegate {
        /// Always show, even if the app is active at the moment.
        #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
        fn will_present(
            &self,
            _center: &UNUserNotificationCenter,
            _notification: &UNNotification,
            completion_handler: &block2::DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
        ) {
            completion_handler.call((UNNotificationPresentationOptions::Sound
                | UNNotificationPresentationOptions::Banner,));
        }
    }
);

impl NotificationCenterDelegate {
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(());
        // SAFETY: `init` of the NSObject superclass, on an allocated object
        // whose (empty) ivars are set.
        unsafe { msg_send![super(this), init] }
    }
}

/// `setUserNotificationCenterDelegate()`, once per process.
pub fn set_delegate() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let delegate = NotificationCenterDelegate::new();
        UNUserNotificationCenter::currentNotificationCenter()
            .setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
        // The center holds the delegate weakly: it lives as long as the
        // process, like upstream's object allocated in `dispatch_once`.
        std::mem::forget(delegate);
    });
}

/// `checkNotificationAuth(Default)`: asks for alerts and sounds (macOS asks
/// the user the first time only).
pub fn check_auth() {
    let block = RcBlock::new(|granted: Bool, error: *mut NSError| {
        if granted.as_bool() {
            log::debug!(target: LOG, "Authorization for notifications has been granted, can display notifications.");
            return;
        }
        log::debug!(target: LOG, "Authorization for notifications not granted.");
        // SAFETY: the completion handler gets a valid NSError or null, alive
        // for the duration of the call.
        if let Some(error) = unsafe { error.as_ref() } {
            log::warn!(target: LOG, "Error from notification center: {}", error.localizedDescription());
        }
    });
    UNUserNotificationCenter::currentNotificationCenter()
        .requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &block,
        );
}

/// `sendOsXUserNotification(title, message)`: one "GENERAL" notification,
/// which replaces the previous one (the same identifier, as upstream).
pub fn send(title: &str, message: &str) {
    let center = UNUserNotificationCenter::currentNotificationCenter();
    check_auth();
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(title));
    content.setBody(&NSString::from_str(message));
    content.setSound(Some(&UNNotificationSound::defaultSound()));
    content.setCategoryIdentifier(ns_string!("GENERAL"));
    let trigger = UNTimeIntervalNotificationTrigger::triggerWithTimeInterval_repeats(1.0, false);
    let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
        ns_string!("NCUserNotification"),
        &content,
        Some(&trigger),
    );
    center.addNotificationRequest_withCompletionHandler(&request, None);
}
