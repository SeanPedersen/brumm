//! What the desktop window does for the daemon each frame: reports its focus (notifications
//! pause while it has it), forwards sound settings and shows the call microphone's meter
//! (calls run in the daemon), applies "show" and "close" requests, and passes on the ☰ menu's
//! background switch and Quit.

use brumm_audio::SoundSettings;

use crate::{
    bridge::CoreBridge,
    state::AppState,
    ui::{ViewState, sound::SoundUi},
};

#[derive(Default)]
pub struct WindowLink {
    focused: Option<bool>,
    /// The sound settings as the daemon last got them; the first look only records them.
    sound: Option<SoundSettings>,
    watching_meter: bool,
}

impl WindowLink {
    pub fn tick(
        &mut self,
        ctx: &egui::Context,
        core: &mut CoreBridge,
        state: &mut AppState,
        view: &mut ViewState,
    ) {
        if core.should_close() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        let focused = ctx.input(|input| input.viewport().focused.unwrap_or(false));
        if self.focused != Some(focused) {
            self.focused = Some(focused);
            core.set_focused(focused);
        }
        if let Some(conversation) = core.take_show() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            if let Some(conversation) = conversation.filter(|chat| state.knows_chat(chat)) {
                state.select(conversation, ctx);
                view.narrow.open_chat();
                core.send(state.load_command(conversation));
            }
        }
        view.background = core.background();
        if let Some(enabled) = view.background_requested.take() {
            core.set_background(enabled);
        }
        if std::mem::take(&mut view.quit_requested) {
            core.quit();
        }
    }

    /// Call before the sound window runs: while it is open during a call, its meter shows the
    /// daemon's call microphone.
    pub fn call_meter(&mut self, core: &mut CoreBridge, sound: &mut SoundUi, call_running: bool) {
        let watch = sound.is_open() && call_running;
        if watch != self.watching_meter {
            self.watching_meter = watch;
            core.watch_meter(watch);
        }
        sound.set_call_meter(core.meter().filter(|_| watch));
    }

    /// Call after the sound window ran this frame.
    pub fn forward_sound(&mut self, core: &CoreBridge, settings: SoundSettings) {
        match &self.sound {
            Some(sent) if *sent == settings => {}
            Some(_) => {
                core.sound_changed(settings.to_text());
                self.sound = Some(settings);
            }
            None => self.sound = Some(settings),
        }
    }
}
