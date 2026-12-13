//! What a new user sees instead of an empty chat list: how people find each other in Brumm
//! (no phone numbers, no directory: an invite link or code) and the way to send one.

use crate::ui::{add_contact::AddContactView, theme};

const TOP_SPACE: f32 = 24.0;
const SIDE_PADDING: i8 = 16;
const TITLE_SIZE: f32 = 20.0;
const GAP: f32 = 8.0;

/// Nobody to chat with yet, and no invite on its way.
pub fn is_due(contact_count: usize, group_count: usize, pending_count: usize) -> bool {
    contact_count == 0 && group_count == 0 && pending_count == 0
}

pub fn show(ui: &mut egui::Ui, add_contact: &mut AddContactView) {
    egui::Frame::new()
        .inner_margin(egui::Margin::symmetric(SIDE_PADDING, 0))
        .show(ui, |ui| {
            ui.add_space(TOP_SPACE);
            ui.label(
                egui::RichText::new("Start your first chat")
                    .size(TITLE_SIZE)
                    .strong(),
            );
            ui.add_space(GAP);
            ui.label(
                "Brumm has no phone numbers and no central directory. Friends add you with \
                 your invite: send them the link in any app, or let them scan your code.",
            );
            ui.add_space(GAP);
            let size = egui::vec2(ui.available_width(), theme::TOUCH_BUTTON_HEIGHT);
            if ui
                .add(theme::primary_button("Invite a friend").min_size(size))
                .clicked()
            {
                add_contact.open = true;
            }
            ui.add_space(GAP);
            ui.label(
                egui::RichText::new(
                    "Got a link from a friend? Tap it, or paste it under “Invite a friend”.",
                )
                .small()
                .color(theme::MUTED_TEXT),
            );
        });
}
