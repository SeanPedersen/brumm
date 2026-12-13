//! brumm patch: opens a URL of any scheme (`mailto:`, `tel:`, ...) on iOS through
//! `UIApplication`. The `webbrowser` crate only accepts http(s) there.

#[cfg(target_os = "ios")]
pub use ios::open_url;

#[cfg(target_os = "ios")]
mod ios {
    use objc2_foundation::{MainThreadMarker, NSDictionary, NSString, NSURL};
    use objc2_ui_kit::UIApplication;

    /// Hands `url` to the system. Returns false when it cannot be handed over
    /// (not the main thread, or an unparsable URL).
    pub fn open_url(url: &str) -> bool {
        let Some(main_thread) = MainThreadMarker::new() else {
            return false;
        };
        let Some(parsed) = NSURL::URLWithString(&NSString::from_str(url)) else {
            return false;
        };
        let application = UIApplication::sharedApplication(main_thread);
        #[expect(unsafe_code)]
        // SAFETY: called on the main thread with a valid URL, empty options and no completion handler.
        unsafe {
            application.openURL_options_completionHandler(&parsed, &NSDictionary::new(), None);
        }
        true
    }
}
