//! People on their way to becoming contacts, above the chat list:
//! - requests through an introduction, with Accept / Decline (SPEC.md §5.2);
//! - invites we accepted and requests we sent, until the other side answers. An offline inviter
//!   answers once it opens Brumm, which can take days: the row says so and can be dropped.

use brumm_core::api::{Command, PendingContactView};
use egui::Sense;

use crate::{
    state::AppState,
    ui::{icons, theme},
};

const ROW_PAD_X: i8 = 12;
const ROW_PAD_Y: i8 = 8;
const STATUS_ICON: f32 = 12.0;

pub fn rows(ui: &mut egui::Ui, state: &AppState, commands: &mut Vec<Command>) {
    for request in &state.contact_requests {
        row_frame(ui, |ui| {
            ui.label(egui::RichText::new(&request.display_name).strong());
            ui.label(
                egui::RichText::new(format!(
                    "Introduced by {} · {}",
                    request.introducer_name, request.fingerprint
                ))
                .small()
                .color(theme::MUTED_TEXT),
            );
            ui.horizontal(|ui| {
                let user_key = request.user_key;
                if ui.button("Accept").clicked() {
                    commands.push(Command::AcceptContactRequest { user_key });
                }
                if ui.button("Decline").clicked() {
                    commands.push(Command::DeclineContactRequest { user_key });
                }
            });
        });
    }
    for pending in &state.pending_contacts {
        row_frame(ui, |ui| {
            ui.label(egui::RichText::new(&pending.display_name).strong());
            ui.horizontal(|ui| {
                if pending.posted {
                    let icon = egui::vec2(STATUS_ICON, STATUS_ICON);
                    let (rect, _) = ui.allocate_exact_size(icon, Sense::hover());
                    icons::clock(ui.painter(), rect, theme::MUTED_TEXT);
                } else {
                    ui.add(egui::Spinner::new().size(STATUS_ICON));
                }
                ui.label(
                    egui::RichText::new(status(pending))
                        .small()
                        .color(theme::MUTED_TEXT),
                );
                if ui.small_button("Cancel").clicked() {
                    commands.push(Command::CancelPendingContact {
                        user_key: pending.user_key,
                    });
                }
            });
        });
    }
}

fn row_frame(ui: &mut egui::Ui, content: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(theme::ROW_HOVER)
        .inner_margin(egui::Margin::symmetric(ROW_PAD_X, ROW_PAD_Y))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui);
        });
}

fn status(pending: &PendingContactView) -> String {
    match (pending.posted, pending.request) {
        (false, _) => "Connecting…".to_owned(),
        (true, true) => format!("Waiting for {} to accept…", pending.display_name),
        (true, false) => format!("Waiting for {} to open Brumm…", pending.display_name),
    }
}
