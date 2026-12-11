//! Phones and tablets (primary pointer is a finger). There, Enter on the on-screen keyboard
//! inserts a newline, and the send button is backed by a real DOM element: a tap on the canvas
//! makes the browser move focus away from the hidden text input, which closes the keyboard. A
//! transparent element that swallows the press keeps the input focused.
//!
//! Touch is decided by the input, not the platform: a native build on a Linux phone (or a laptop
//! with a touchscreen) gets fingers too. egui backends emit `Event::Touch` next to the pointer
//! events they emulate for the first finger, so the latest input says which one is in use.

#[cfg(target_family = "wasm")]
mod imp {
    use std::{
        cell::{Cell, RefCell},
        sync::{
            OnceLock,
            atomic::{AtomicBool, Ordering},
        },
    };

    use wasm_bindgen::{JsCast, closure::Closure};
    use web_sys::HtmlElement;

    const COARSE_POINTER_QUERY: &str = "(pointer: coarse)";
    const LONG_PRESS_MS: f64 = 500.0;
    const TOUCH_MOVE_SLOP: f32 = 10.0;
    const CANVAS_ID: &str = "brumm-canvas";
    const OVERLAY_Z_INDEX: &str = "10";
    const PRESS_EVENTS: [&str; 3] = ["pointerdown", "mousedown", "touchstart"];
    const RELEASE_EVENT: &str = "pointerup";

    static TAPPED: AtomicBool = AtomicBool::new(false);

    #[derive(Default)]
    struct Overlay {
        element: Option<HtmlElement>,
        /// What the frame asked for; applied once at the end of the frame.
        wanted: Option<egui::Rect>,
        placed: Option<egui::Rect>,
    }

    thread_local! {
        /// Where the composer's text input is drawn this frame (canvas points).
        static INPUT_RECT: Cell<Option<egui::Rect>> = const { Cell::new(None) };
        /// Start (event time, canvas point) of the touch that began over the composer.
        static PRESS: Cell<Option<(f64, egui::Pos2)>> = const { Cell::new(None) };
        static FOCUS_LISTENER_INSTALLED: Cell<bool> = const { Cell::new(false) };
        static OVERLAY: RefCell<Overlay> = RefCell::new(Overlay::default());
    }

    pub fn coarse_pointer() -> bool {
        static COARSE: OnceLock<bool> = OnceLock::new();
        *COARSE.get_or_init(|| {
            web_sys::window()
                .and_then(|window| window.match_media(COARSE_POINTER_QUERY).ok().flatten())
                .is_some_and(|query| query.matches())
        })
    }

    pub fn begin_frame() {
        INPUT_RECT.set(None);
        OVERLAY.with_borrow_mut(|overlay| overlay.wanted = None);
    }

    /// The send button is drawn at `rect` (canvas points) this frame.
    pub fn send_button_at(ctx: &egui::Context, rect: egui::Rect) {
        if !super::is_touch_device(ctx) {
            return;
        }
        OVERLAY.with_borrow_mut(|overlay| {
            if overlay.element.is_none() {
                overlay.element = create_element(ctx);
            }
            overlay.wanted = Some(rect);
        });
    }

    /// The composer's text input is drawn at `rect`. iOS only opens the keyboard (and only allows
    /// a clipboard read) from inside the touch event itself, while eframe reacts a frame later.
    /// So the handlers below act on a lifted finger over this rect right away: a tap focuses the
    /// hidden text input, a long press reads the clipboard (Safari's own "Paste" bubble) into the draft.
    pub fn composer_input_at(ctx: &egui::Context, rect: egui::Rect) {
        if !super::is_touch_device(ctx) {
            return;
        }
        INPUT_RECT.set(Some(rect));
        if FOCUS_LISTENER_INSTALLED.replace(true) {
            return;
        }
        install_touch_handlers(ctx.clone());
    }

    fn install_touch_handlers(ctx: egui::Context) {
        let Some(document) = web_sys::window().and_then(|window| window.document()) else {
            return;
        };
        let on_touch_start =
            Closure::<dyn FnMut(web_sys::TouchEvent)>::new(|event: web_sys::TouchEvent| {
                let press = composer_touch_point(&event).map(|point| (event.time_stamp(), point));
                PRESS.set(press);
            });
        let on_touch_end =
            Closure::<dyn FnMut(web_sys::TouchEvent)>::new(move |event: web_sys::TouchEvent| {
                let Some(point) = composer_touch_point(&event) else {
                    return;
                };
                let was_long_press = PRESS.take().is_some_and(|(started, origin)| {
                    event.time_stamp() - started >= LONG_PRESS_MS
                        && origin.distance(point) <= TOUCH_MOVE_SLOP
                });
                if was_long_press {
                    crate::web_clipboard::request(&ctx);
                } else {
                    focus_text_agent();
                }
            });
        for (name, closure) in [("touchstart", on_touch_start), ("touchend", on_touch_end)] {
            let _ =
                document.add_event_listener_with_callback(name, closure.as_ref().unchecked_ref());
            closure.forget();
        }
    }

    /// The first changed touch, in canvas points, if it is over the composer's input.
    fn composer_touch_point(event: &web_sys::TouchEvent) -> Option<egui::Pos2> {
        let rect = INPUT_RECT.get()?;
        let touch = event.changed_touches().get(0)?;
        let bounds = canvas_element()?.get_bounding_client_rect();
        let point = egui::pos2(
            touch.client_x() as f32 - bounds.left() as f32,
            touch.client_y() as f32 - bounds.top() as f32,
        );
        rect.contains(point).then_some(point)
    }

    fn focus_text_agent() {
        let Some(agent) = canvas_element()
            .and_then(|canvas| canvas.next_element_sibling())
            .and_then(|element| element.dyn_into::<HtmlElement>().ok())
        else {
            return;
        };
        let options = web_sys::FocusOptions::new();
        options.set_prevent_scroll(true);
        let _ = agent.focus_with_options(&options);
    }

    fn canvas_element() -> Option<web_sys::Element> {
        web_sys::window()?.document()?.get_element_by_id(CANVAS_ID)
    }

    pub fn end_frame() {
        OVERLAY.with_borrow_mut(|overlay| {
            if overlay.wanted == overlay.placed {
                return;
            }
            let Some(element) = &overlay.element else {
                return;
            };
            apply(element, overlay.wanted);
            overlay.placed = overlay.wanted;
        });
    }

    pub fn take_send_tap() -> bool {
        TAPPED.swap(false, Ordering::Relaxed)
    }

    fn apply(element: &HtmlElement, rect: Option<egui::Rect>) {
        let style = element.style();
        let Some(rect) = rect else {
            let _ = style.set_property("display", "none");
            return;
        };
        let canvas_origin = web_sys::window()
            .and_then(|window| window.document())
            .and_then(|document| document.get_element_by_id(CANVAS_ID))
            .map(|canvas| canvas.get_bounding_client_rect())
            .map_or((0.0, 0.0), |bounds| (bounds.left(), bounds.top()));
        let px = |value: f64| format!("{value}px");
        let _ = style.set_property("display", "block");
        let _ = style.set_property("left", &px(canvas_origin.0 + f64::from(rect.min.x)));
        let _ = style.set_property("top", &px(canvas_origin.1 + f64::from(rect.min.y)));
        let _ = style.set_property("width", &px(f64::from(rect.width())));
        let _ = style.set_property("height", &px(f64::from(rect.height())));
    }

    fn create_element(ctx: &egui::Context) -> Option<HtmlElement> {
        let document = web_sys::window()?.document()?;
        let element = document
            .create_element("div")
            .ok()?
            .dyn_into::<HtmlElement>()
            .ok()?;
        let style = element.style();
        for (name, value) in [
            ("position", "fixed"),
            ("display", "none"),
            ("z-index", OVERLAY_Z_INDEX),
            ("touch-action", "none"),
            ("background", "transparent"),
        ] {
            let _ = style.set_property(name, value);
        }
        for event in PRESS_EVENTS {
            let swallow = Closure::<dyn FnMut(web_sys::Event)>::new(|event: web_sys::Event| {
                event.prevent_default();
                event.stop_propagation();
            });
            element
                .add_event_listener_with_callback(event, swallow.as_ref().unchecked_ref())
                .ok()?;
            swallow.forget();
        }
        let ctx = ctx.clone();
        let tap = Closure::<dyn FnMut(web_sys::Event)>::new(move |event: web_sys::Event| {
            event.prevent_default();
            TAPPED.store(true, Ordering::Relaxed);
            ctx.request_repaint();
        });
        element
            .add_event_listener_with_callback(RELEASE_EVENT, tap.as_ref().unchecked_ref())
            .ok()?;
        tap.forget();
        document.body()?.append_child(&element).ok()?;
        Some(element)
    }
}

#[cfg(not(target_family = "wasm"))]
mod imp {
    pub fn coarse_pointer() -> bool {
        false
    }

    pub fn composer_input_at(_ctx: &egui::Context, _rect: egui::Rect) {}

    pub fn begin_frame() {}

    pub fn send_button_at(_ctx: &egui::Context, _rect: egui::Rect) {}

    pub fn end_frame() {}

    pub fn take_send_tap() -> bool {
        false
    }
}

pub use imp::{composer_input_at, end_frame, send_button_at, take_send_tap};

/// egui temp data: whether the latest pointer input came from a finger.
fn last_input_touch_id() -> egui::Id {
    egui::Id::NULL.with("last_input_touch")
}

/// Call once per frame, before any widget asks `is_touch_device`.
pub fn begin_frame(ctx: &egui::Context) {
    imp::begin_frame();
    observe_input(ctx);
}

/// A frame with touch events means touch. Mouse motion or a wheel while no finger is down means
/// a mouse. Emulated pointer events arrive in the same frame as their touch event, so they never
/// flip the state back.
pub fn observe_input(ctx: &egui::Context) {
    let observed = ctx.input(|input| {
        let events = &input.raw.events;
        if events
            .iter()
            .any(|event| matches!(event, egui::Event::Touch { .. }))
        {
            return Some(true);
        }
        let mouse_used = !input.any_touches()
            && events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::PointerMoved(_) | egui::Event::MouseWheel { .. }
                )
            });
        mouse_used.then_some(false)
    });
    if let Some(touch) = observed {
        ctx.data_mut(|data| data.insert_temp(last_input_touch_id(), touch));
    }
}

/// True while the user works with fingers: a phone browser (coarse pointer) or the latest
/// input was a touch.
pub fn is_touch_device(ctx: &egui::Context) -> bool {
    imp::coarse_pointer() || ctx.data(|data| data.get_temp(last_input_touch_id()).unwrap_or(false))
}
