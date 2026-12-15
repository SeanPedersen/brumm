//! Top-level eframe app: pumps core events into [`AppState`] and routes to the screen
//! for the current phase. Screens return [`Command`]s instead of talking to the core.

use brumm_core::api::Command;

#[cfg(not(target_family = "wasm"))]
use crate::window_size::WindowSize;
use crate::{
    bridge::CoreBridge,
    preview::PreviewLoader,
    state::{AppState, Phase},
    ui,
};

pub struct BrummApp {
    core: CoreBridge,
    state: AppState,
    view: ui::ViewState,
    /// The browser owns the tab size; only the desktop window remembers its size.
    #[cfg(not(target_family = "wasm"))]
    window_size: WindowSize,
    /// Focus, show/close requests and settings exchanged with `brumm --background`.
    #[cfg(desktop)]
    window_link: crate::desktop::window::WindowLink,
    previews: PreviewLoader,
    /// Sound settings: outlive the view state (a log-out keeps them).
    sound: ui::sound::SoundUi,
    /// Voice message recorder and player (shares the sound settings' devices).
    voice: ui::voice::VoiceUi,
    #[cfg(target_os = "ios")]
    push: crate::ios_push::PushRegistration,
    /// An invite link the app was opened with, kept until the main screen can show it.
    opened_invite: Option<String>,
}

impl BrummApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        core: CoreBridge,
        #[cfg(not(target_family = "wasm"))] window_size: WindowSize,
        #[cfg(not(target_family = "wasm"))] sound: brumm_audio::Controls,
    ) -> Self {
        ui::theme::apply(&cc.egui_ctx);
        // After the text fonts, before any sans-serif fallback that also has emoji outlines.
        cc.egui_ctx
            .add_font_provider(std::sync::Arc::new(ui::emoji_font::ColorEmojiFont::new()));
        // iOS: its emoji font needs CoreText.
        #[cfg(target_os = "ios")]
        for rasterizer in ui::apple_emoji::rasterizers() {
            cc.egui_ctx.add_glyph_rasterizer(rasterizer);
        }
        egui_extras::install_image_loaders(&cc.egui_ctx);
        #[cfg(not(target_family = "wasm"))]
        core.send_on_suspend(Command::Background);
        Self {
            core,
            state: AppState::default(),
            view: ui::ViewState::default(),
            #[cfg(not(target_family = "wasm"))]
            window_size,
            #[cfg(desktop)]
            window_link: Default::default(),
            previews: PreviewLoader::start(),
            #[cfg(not(target_family = "wasm"))]
            voice: ui::voice::VoiceUi::new(sound.clone()),
            #[cfg(target_family = "wasm")]
            voice: ui::voice::VoiceUi,
            #[cfg(not(target_family = "wasm"))]
            sound: ui::sound::SoundUi::new(sound),
            #[cfg(target_family = "wasm")]
            sound: ui::sound::SoundUi,
            #[cfg(target_os = "ios")]
            push: Default::default(),
            opened_invite: None,
        }
    }
}

impl eframe::App for BrummApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        #[cfg(not(target_family = "wasm"))]
        {
            // Points, including on Wayland where the native inner rect is unavailable.
            let size = ctx.input(|input| input.viewport_rect().size());
            self.window_size.observe(size);
            self.window_size.flush_if_due();
        }
        #[cfg(desktop)]
        if self.core.take_reattached() {
            // A new daemon: its `Ready` rebuilds everything.
            self.state = AppState::default();
            self.view = ui::ViewState::default();
            self.voice.reset();
        }
        for event in self.core.drain() {
            match event {
                brumm_core::api::Event::Error(_) => self.view.onboarding.allow_retry(),
                brumm_core::api::Event::LoggedOut => {
                    self.view = ui::ViewState::default();
                    self.voice.reset();
                    #[cfg(target_os = "ios")]
                    {
                        self.push = Default::default();
                    }
                }
                _ => {}
            }
            self.state.apply(event, ctx);
        }
        #[cfg(desktop)]
        self.window_link
            .tick(ctx, &mut self.core, &mut self.state, &mut self.view);
        if let Some(link) = crate::invite_links::take_opened() {
            self.opened_invite = Some(link);
        }
        if crate::page::take_resumed() {
            self.core.send(Command::Resume);
        }
        #[cfg(target_os = "ios")]
        if let Some(command) = self
            .push
            .poll(self.state.profile.is_some(), std::time::Instant::now())
        {
            self.core.send(command);
        }
        while let Some(job) = self.state.take_pending_preview() {
            self.previews.submit(
                job.conversation,
                job.id,
                job.bytes,
                job.max_edge,
                ctx.clone(),
            );
        }
        for ready in self.previews.poll() {
            if let (Some(bytes), Some((width, height))) = (ready.persist, ready.source_size) {
                self.core.send(brumm_core::api::Command::StoreImagePreview {
                    conversation: ready.conversation,
                    id: ready.id,
                    width,
                    height,
                    max_edge: ready.max_edge,
                    bytes,
                });
            }
            self.state
                .install_attachment((ready.conversation, ready.id), ready.loaded, ctx);
        }
    }

    /// The safe-area strips on iOS are outside every panel; paint them like the panels.
    #[cfg(target_os = "ios")]
    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        visuals.panel_fill.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let mut commands: Vec<Command> = Vec::new();
        crate::touch::begin_frame(ui.ctx());
        // iOS draws under the status bar and home indicator: lay the UI out inside the safe area.
        #[cfg(target_os = "ios")]
        let mut safe_ui = ui.new_child(egui::UiBuilder::new().max_rect(ui.ctx().content_rect()));
        #[cfg(target_os = "ios")]
        let ui = &mut safe_ui;
        ui::errors::show(ui, &mut self.state);
        match self.state.phase() {
            Phase::Starting => ui::starting::show(ui, self.core.profile_in_use()),
            Phase::Onboarding => ui::onboarding::show(
                ui,
                &mut self.view.onboarding,
                self.state.link_ticket.as_deref(),
                &mut commands,
            ),
            Phase::Main => {
                if let Some(link) = self.opened_invite.take() {
                    self.view.add_contact.open_with(link);
                }
                ui::call::show_bar(
                    ui,
                    &mut self.state,
                    &mut self.view.call,
                    &mut self.sound,
                    &mut commands,
                );
                self.voice.tick(ui.ctx(), &self.state, &mut commands);
                ui::main_screen::show(
                    ui,
                    &mut self.state,
                    &mut self.view,
                    &mut self.voice,
                    &mut commands,
                );
                if std::mem::take(&mut self.view.sound_requested) {
                    self.sound.open();
                }
                let call_running = !ui::call::idle(&self.state);
                #[cfg(desktop)]
                self.window_link
                    .call_meter(&mut self.core, &mut self.sound, call_running);
                self.sound.show(ui.ctx(), call_running);
                #[cfg(desktop)]
                self.window_link
                    .forward_sound(&self.core, self.sound.controls().settings());
            }
            Phase::Revoked => ui::revoked::show(ui, &mut self.state, &mut commands),
        }
        crate::touch::end_frame();
        let stale = std::mem::take(&mut self.state.stale_conversations);
        for conversation in stale {
            commands.push(self.state.load_command(conversation));
        }
        if let Some(conversation) = self.state.remember_open.take() {
            commands.push(Command::RememberOpenChat { conversation });
        }
        for command in commands {
            self.core.send(command);
        }
    }

    #[cfg(all(not(target_family = "wasm"), not(target_os = "ios")))]
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.window_size.flush();
    }

    /// wgpu builds have no GL context to hand over.
    #[cfg(target_os = "ios")]
    fn on_exit(&mut self) {
        self.window_size.flush();
    }
}
