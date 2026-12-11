//! Splash shown until the core reports `Ready`. While another brumm process holds this
//! profile, it says so instead of spinning: the core starts once that process is closed.

use crate::ui::theme;

const PROFILE_IN_USE_TITLE: &str = "brumm is already open with this profile";
const PROFILE_IN_USE_HINT: &str =
    "Close the other brumm window. This one starts as soon as it is gone.";
const QUIT_LABEL: &str = "Quit";
const LINE_GAP: f32 = 8.0;
const BUTTON_GAP: f32 = 16.0;

pub fn show(ui: &mut egui::Ui, profile_in_use: bool) {
    egui::CentralPanel::default().show(ui, |ui| {
        if !profile_in_use {
            ui.centered_and_justified(|ui| {
                ui.spinner();
            });
            return;
        }
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() / 3.0);
            ui.heading(PROFILE_IN_USE_TITLE);
            ui.add_space(LINE_GAP);
            ui.label(egui::RichText::new(PROFILE_IN_USE_HINT).color(theme::MUTED_TEXT));
            ui.add_space(BUTTON_GAP);
            if ui.button(QUIT_LABEL).clicked() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
        });
    });
}
