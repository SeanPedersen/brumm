#[cfg(target_os = "ios")]
pub use ios::{get_safe_area_insets, observe_keyboard};

#[cfg(target_os = "ios")]
mod ios {
    use egui::{SafeAreaInsets, epaint::MarginF32};
    use objc2::{ClassType, rc::Retained};
    use objc2::runtime::AnyObject;
    use objc2_foundation::{
        MainThreadMarker, NSDictionary, NSNotification, NSNotificationCenter, NSObjectProtocol,
        NSValue,
    };
    use objc2_ui_kit::{
        UIApplication, UIKeyboardFrameEndUserInfoKey, UIKeyboardWillChangeFrameNotification,
        NSValueUIGeometryExtensions, UIKeyboardWillHideNotification, UISceneActivationState, UIWindowScene,
    };
    use std::ptr::NonNull;
    use std::sync::Once;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// brumm patch: how far the on-screen keyboard reaches into the window, in points, as `f32`
    /// bits. Written by the keyboard notification block, read lock-free while building input.
    static KEYBOARD_OVERLAP_BITS: AtomicU32 = AtomicU32::new(0);
    static OBSERVE_ONCE: Once = Once::new();

    /// brumm patch: registers (once) for keyboard frame changes. The overlap is stored in
    /// [`KEYBOARD_OVERLAP_BITS`] and `egui_ctx` is asked to repaint so the layout follows.
    /// winit 0.30 does not report the keyboard frame.
    pub fn observe_keyboard(egui_ctx: egui::Context) {
        OBSERVE_ONCE.call_once(|| {
            let center = NSNotificationCenter::defaultCenter();
            for name in [
                // SAFETY: reading immutable UIKit string constants.
                #[expect(unsafe_code)]
                unsafe {
                    UIKeyboardWillChangeFrameNotification
                },
                #[expect(unsafe_code)]
                unsafe {
                    UIKeyboardWillHideNotification
                },
            ] {
                let ctx = egui_ctx.clone();
                let block = block2::RcBlock::new(move |note: NonNull<NSNotification>| {
                    // SAFETY: UIKit passes a valid notification for the call's duration.
                    #[expect(unsafe_code)]
                    let note = unsafe { note.as_ref() };
                    let overlap = keyboard_overlap(note);
                    let old = f32::from_bits(KEYBOARD_OVERLAP_BITS.load(Ordering::Relaxed));
                    KEYBOARD_OVERLAP_BITS.store(overlap.to_bits(), Ordering::Relaxed);
                    if (old - overlap).abs() > f32::EPSILON {
                        ctx.request_repaint();
                    }
                });
                // SAFETY: the block only touches atomics and a thread-safe egui context; the
                // observer lives for the whole process, so the returned token is leaked.
                #[expect(unsafe_code)]
                let token = unsafe {
                    center.addObserverForName_object_queue_usingBlock(
                        Some(name),
                        None,
                        None,
                        &block,
                    )
                };
                std::mem::forget(token);
            }
        });
    }

    /// Height of the keyboard's overlap with the key window; 0 when hidden (frame off-screen).
    fn keyboard_overlap(note: &NSNotification) -> f32 {
        let Some(window_height) = key_window_height() else {
            return 0.0;
        };
        let Some(info) = note.userInfo() else {
            return 0.0;
        };
        // SAFETY: the user info of keyboard notifications maps string keys to objects.
        #[expect(unsafe_code)]
        let info: &NSDictionary<objc2_foundation::NSString, AnyObject> =
            unsafe { &*(Retained::as_ptr(&info) as *const _) };
        // SAFETY: the key is an immutable UIKit constant.
        #[expect(unsafe_code)]
        let key = unsafe { UIKeyboardFrameEndUserInfoKey };
        let Some(value) = info.objectForKey(key) else {
            return 0.0;
        };
        let Some(value) = value.downcast_ref::<NSValue>() else {
            return 0.0;
        };
        // SAFETY: `CGRectValue` is valid on the frame NSValue UIKit supplies.
        #[expect(unsafe_code)]
        let rect = unsafe { value.CGRectValue() };
        (window_height as f32 - rect.origin.y as f32).max(0.0)
    }

    fn key_window_height() -> Option<f64> {
        let mtm = MainThreadMarker::new()?;
        let app = UIApplication::sharedApplication(mtm);
        for scene in app.connectedScenes() {
            if scene.isKindOfClass(UIWindowScene::class()) {
                // SAFETY: class kind was checked above with `isKindOfClass`.
                #[expect(unsafe_code)]
                let scene = unsafe { Retained::cast_unchecked::<UIWindowScene>(scene.clone()) };
                if let Some(window) = scene.keyWindow() {
                    return Some(window.bounds().size.height);
                }
            }
        }
        None
    }

    /// Gets the ios safe area insets.
    ///
    /// A safe area defines the area within a view that isn’t covered by a navigation bar, tab bar,
    /// toolbar, or other views a window might provide. Safe areas are essential for avoiding a
    /// device’s interactive and display features, like Dynamic Island on iPhone or the camera
    /// housing on some Mac models.
    ///
    /// Once winit v0.31 has been released this can be removed in favor of
    /// `winit::Window::safe_area`.
    pub fn get_safe_area_insets() -> SafeAreaInsets {
        let mut insets = system_safe_area_insets();
        // The keyboard covers the home indicator, so it replaces the bottom inset, not adds to it.
        let keyboard = f32::from_bits(KEYBOARD_OVERLAP_BITS.load(Ordering::Relaxed));
        insets.0.bottom = insets.0.bottom.max(keyboard);
        insets
    }

    fn system_safe_area_insets() -> SafeAreaInsets {
        let Some(main_thread_marker) = MainThreadMarker::new() else {
            log::error!("Getting safe area insets needs to be performed on the main thread");
            return SafeAreaInsets::default();
        };

        let app = UIApplication::sharedApplication(main_thread_marker);

        #[expect(unsafe_code)]
        unsafe {
            // Look for the first window scene that's in the foreground
            for scene in app.connectedScenes() {
                if scene.isKindOfClass(UIWindowScene::class())
                    && matches!(
                        scene.activationState(),
                        UISceneActivationState::ForegroundActive
                            | UISceneActivationState::ForegroundInactive
                    )
                {
                    // SAFETY: class kind was checked above with `isKindOfClass`
                    let window_scene = Retained::cast_unchecked::<UIWindowScene>(scene.clone());
                    if let Some(window) = window_scene.keyWindow() {
                        let insets = window.safeAreaInsets();
                        return SafeAreaInsets(MarginF32 {
                            top: insets.top as f32,
                            left: insets.left as f32,
                            right: insets.right as f32,
                            bottom: insets.bottom as f32,
                        });
                    }
                }
            }
        }

        SafeAreaInsets::default()
    }
}
