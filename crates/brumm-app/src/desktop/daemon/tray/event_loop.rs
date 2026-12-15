//! macOS and Windows: `tray-icon` on a winit event loop without windows. On macOS the process is
//! an accessory app (menu bar icon, no Dock icon) until the window process starts.

use tray_icon::{
    MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem},
};
use winit::{
    application::ApplicationHandler,
    event::{StartCause, WindowEvent},
    event_loop::{ActiveEventLoop, ControlFlow, EventLoop},
    window::WindowId,
};

use super::{OPEN_LABEL, OnAction, QUIT_LABEL, TOOLTIP, TrayAction, icon_rgba};

enum UserEvent {
    Tray(TrayIconEvent),
    Menu(MenuEvent),
    DaemonDone,
}

struct App {
    on_action: OnAction,
    open_id: Option<MenuId>,
    quit_id: Option<MenuId>,
    tray: Option<TrayIcon>,
}

impl App {
    /// Only once the loop runs (macOS requires it).
    fn build_tray(&mut self) {
        let menu = Menu::new();
        let open = MenuItem::new(OPEN_LABEL, true, None);
        let quit = MenuItem::new(QUIT_LABEL, true, None);
        let appended = menu.append_items(&[&open, &PredefinedMenuItem::separator(), &quit]);
        if let Err(err) = appended {
            tracing::warn!(?err, "no tray menu");
        }
        self.open_id = Some(open.id().clone());
        self.quit_id = Some(quit.id().clone());
        let mut builder = TrayIconBuilder::new()
            .with_tooltip(TOOLTIP)
            .with_menu(Box::new(menu));
        if let Some(icon) = icon_rgba().and_then(|rgba| {
            let (width, height) = rgba.dimensions();
            tray_icon::Icon::from_rgba(rgba.into_raw(), width, height).ok()
        }) {
            builder = builder.with_icon(icon);
        }
        match builder.build() {
            Ok(tray) => self.tray = Some(tray),
            Err(err) => tracing::warn!(?err, "no tray icon"),
        }
    }

    fn open(&self) {
        (self.on_action)(TrayAction::Open {
            activation_token: None,
        });
    }
}

impl ApplicationHandler<UserEvent> for App {
    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        if cause == StartCause::Init {
            self.build_tray();
        }
    }

    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}

    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Tray(TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }) => self.open(),
            UserEvent::Tray(_) => {}
            UserEvent::Menu(event) if Some(&event.id) == self.open_id.as_ref() => self.open(),
            UserEvent::Menu(event) if Some(&event.id) == self.quit_id.as_ref() => {
                (self.on_action)(TrayAction::Quit)
            }
            UserEvent::Menu(_) => {}
            UserEvent::DaemonDone => {
                self.tray = None;
                event_loop.exit();
            }
        }
    }
}

/// Runs `daemon` on its own thread and the tray's event loop here until `daemon` returns.
pub fn run<R: Send + 'static>(
    on_action: OnAction,
    daemon: impl FnOnce() -> R + Send + 'static,
) -> R {
    let mut builder = EventLoop::<UserEvent>::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory);
    }
    let event_loop = match builder.build() {
        Ok(event_loop) => event_loop,
        Err(err) => {
            tracing::warn!(?err, "no event loop, running without a tray icon");
            return daemon();
        }
    };
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let tray_proxy = proxy.clone();
    TrayIconEvent::set_event_handler(Some(move |event| {
        let _ = tray_proxy.send_event(UserEvent::Tray(event));
    }));
    let menu_proxy = proxy.clone();
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event| {
        let _ = menu_proxy.send_event(UserEvent::Menu(event));
    })));
    let worker = std::thread::Builder::new()
        .name("brumm-daemon".to_owned())
        .spawn(move || {
            let result = daemon();
            let _ = proxy.send_event(UserEvent::DaemonDone);
            result
        })
        .expect("spawn daemon thread");
    let mut app = App {
        on_action,
        open_id: None,
        quit_id: None,
        tray: None,
    };
    if let Err(err) = event_loop.run_app(&mut app) {
        tracing::warn!(?err, "tray event loop failed");
    }
    worker.join().expect("daemon thread panicked")
}
