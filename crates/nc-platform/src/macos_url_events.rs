// SPDX-FileCopyrightText: 2026 nextcloud-client-rs contributors
// SPDX-License-Identifier: GPL-2.0-or-later

//! The `nc://` links on macOS. Launch Services does not pass a URL on the
//! command line: it sends the running app (started for it if needed) a
//! "get URL" Apple event, which Qt turns into the `QFileOpenEvent` that
//! upstream's `Application::event` hands to `handleUriSchemeRequest`. This
//! installs the same handler with `NSAppleEventManager`; the scheme itself
//! is declared by `CFBundleURLTypes` in `Info.plist`.

use std::sync::OnceLock;

use objc2::rc::Retained;
use objc2::runtime::NSObject;
use objc2::{AllocAnyThread, define_class, msg_send, sel};
use objc2_foundation::{NSAppleEventDescriptor, NSAppleEventManager};

const LOG: &str = "nextcloud.gui.application";

/// `kInternetEventClass` and `kAEGetURL` (both `'GURL'`).
const K_INTERNET_EVENT_CLASS: u32 = u32::from_be_bytes(*b"GURL");
const K_AE_GET_URL: u32 = u32::from_be_bytes(*b"GURL");
/// `keyDirectObject` (`'----'`): the URL.
const KEY_DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

type Handler = Box<dyn Fn(String) + Send + Sync>;

static HANDLER: OnceLock<Handler> = OnceLock::new();

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and the class
    // implements no `dealloc`.
    #[unsafe(super(NSObject))]
    #[name = "NcClientUrlEventHandler"]
    struct UrlEventHandler;

    impl UrlEventHandler {
        /// `handleGetURLEvent:withReplyEvent:`, the selector registered
        /// below.
        #[unsafe(method(handleGetURLEvent:withReplyEvent:))]
        fn handle_get_url_event(
            &self,
            event: &NSAppleEventDescriptor,
            _reply: &NSAppleEventDescriptor,
        ) {
            let url = event
                .paramDescriptorForKeyword(KEY_DIRECT_OBJECT)
                .and_then(|d| d.stringValue())
                .map(|s| s.to_string());
            match (url, HANDLER.get()) {
                (Some(url), Some(handler)) => handler(url),
                (None, _) => log::warn!(target: LOG, "a get URL event without a URL"),
                (Some(_), None) => {}
            }
        }
    }
);

impl UrlEventHandler {
    fn new() -> Retained<Self> {
        let this = Self::alloc().set_ivars(());
        // SAFETY: `init` of the NSObject superclass, on an allocated object
        // whose (empty) ivars are set.
        unsafe { msg_send![super(this), init] }
    }
}

/// Calls `handler` with each `nc://` URL the system sends this app. Must be
/// called before the application finishes launching (before the event
/// loop starts), so that the event of a launch for a link is not missed;
/// later calls are ignored.
pub fn install(handler: impl Fn(String) + Send + Sync + 'static) {
    if HANDLER.set(Box::new(handler)).is_err() {
        return;
    }
    let target = UrlEventHandler::new();
    let manager = NSAppleEventManager::sharedAppleEventManager();
    // SAFETY: `target` is an object that implements the selector, with the
    // `(NSAppleEventDescriptor *, NSAppleEventDescriptor *)` arguments the
    // Apple event manager passes.
    unsafe {
        manager.setEventHandler_andSelector_forEventClass_andEventID(
            &target,
            sel!(handleGetURLEvent:withReplyEvent:),
            K_INTERNET_EVENT_CLASS,
            K_AE_GET_URL,
        );
    }
    // The manager does not retain its handler: it lives as long as the
    // process.
    std::mem::forget(target);
}
