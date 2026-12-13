//! "Add contact" window: share your own invite (share sheet, QR code, link) or accept a friend's.
//! An invite works for anyone for 7 days, so the window creates one as soon as it opens and keeps
//! showing it. A link the app was opened with arrives prefilled, named after its sender.

use brumm_core::{api::Command, invite::Invite};

use crate::{
    invite_links,
    state::AppState,
    ui::{qr::QrCache, theme},
};

const QR_SIZE: f32 = 220.0;
const WINDOW_WIDTH: f32 = 420.0;
/// How long "Copy link" reads "Copied" after a tap (a touch tap leaves no hover state).
const COPIED_FEEDBACK_S: f64 = 2.0;

#[derive(Default)]
pub struct AddContactView {
    pub open: bool,
    pasted_link: String,
    /// `CreateInvite` was sent since the window opened (the link arrives as an event).
    requested: bool,
    /// `ui.input().time` of the last "Copy link" tap.
    copied_at: Option<f64>,
    qr: QrCache,
}

impl AddContactView {
    /// Opens the window with a friend's invite link filled in, ready to connect.
    pub fn open_with(&mut self, link: String) {
        self.open = true;
        self.pasted_link = link;
    }
}

pub fn show(
    ui: &mut egui::Ui,
    state: &mut AppState,
    view: &mut AddContactView,
    commands: &mut Vec<Command>,
) {
    if !view.open {
        view.requested = false;
        return;
    }
    if state.invite_link.is_none() && !view.requested {
        view.requested = true;
        commands.push(Command::CreateInvite);
    }
    let mut open = view.open;
    theme::dialog("Add contact", ui.ctx(), WINDOW_WIDTH)
        .open(&mut open)
        .show(ui.ctx(), |ui| {
            theme::dialog_scroll(ui.ctx()).show(ui, |ui| {
                paste_section(ui, state, view, commands);
                ui.separator();
                share_section(ui, state, view, commands);
            });
        });
    view.open = open;
}

fn share_section(
    ui: &mut egui::Ui,
    state: &AppState,
    view: &mut AddContactView,
    commands: &mut Vec<Command>,
) {
    ui.strong("Invite friends");
    ui.label(
        egui::RichText::new(
            "Anyone with your link can add you for 7 days. Send it in any app, or let them scan \
             the code with their camera.",
        )
        .small()
        .color(theme::MUTED_TEXT),
    );
    let Some(link) = &state.invite_link else {
        ui.spinner();
        return;
    };
    let full_width = egui::vec2(ui.available_width(), theme::TOUCH_BUTTON_HEIGHT);
    if invite_links::CAN_SHARE
        && ui
            .add(theme::primary_button("Share invite").min_size(full_width))
            .clicked()
    {
        invite_links::share(link);
    }
    let qr_size = QR_SIZE.min(ui.available_width());
    ui.vertical_centered(|ui| {
        if let Some(texture) = view.qr.texture(ui.ctx(), link) {
            ui.add(
                egui::Image::from_texture(texture).fit_to_exact_size(egui::vec2(qr_size, qr_size)),
            );
        }
    });
    // Selectable fallback for compositors where programmatic clipboard access fails.
    ui.add(egui::TextEdit::singleline(&mut link.as_str()).desired_width(f32::INFINITY));
    let now = ui.input(|input| input.time);
    let copied = view
        .copied_at
        .is_some_and(|at| now - at < COPIED_FEEDBACK_S);
    ui.horizontal(|ui| {
        if ui
            .button(if copied { "Copied" } else { "Copy link" })
            .clicked()
        {
            ui.ctx().copy_text(link.clone());
            view.copied_at = Some(now);
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(COPIED_FEEDBACK_S));
        }
        if ui
            .button("New link")
            .on_hover_text("For a fresh link; the old one keeps working until it expires")
            .clicked()
        {
            commands.push(Command::CreateInvite);
        }
    });
}

fn paste_section(
    ui: &mut egui::Ui,
    state: &mut AppState,
    view: &mut AddContactView,
    commands: &mut Vec<Command>,
) {
    ui.strong("Got an invite from a friend?");
    ui.add(
        egui::TextEdit::singleline(&mut view.pasted_link)
            .hint_text("paste the link here")
            .desired_width(f32::INFINITY),
    );
    let inviter = Invite::from_link(&view.pasted_link)
        .ok()
        .map(|invite| invite.display_name);
    if let Some(name) = &inviter {
        ui.label(egui::RichText::new(format!("Invite from {name}")).color(theme::ACCENT_LIGHT));
    }
    ui.horizontal(|ui| {
        let can_connect = inviter.is_some() && !state.connecting;
        if ui
            .add_enabled(can_connect, theme::primary_button("Connect"))
            .clicked()
        {
            state.connecting = true;
            commands.push(Command::AcceptInvite {
                link: std::mem::take(&mut view.pasted_link),
            });
        }
        if state.connecting {
            ui.spinner();
            ui.label("connecting…");
        }
    });
    if let Some(newest) = state
        .pending_contacts
        .last()
        .filter(|pending| pending.posted)
    {
        ui.label(
            egui::RichText::new(format!(
                "{} is offline. You'll be connected when they next open Brumm.",
                newest.display_name
            ))
            .small()
            .color(theme::MUTED_TEXT),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHONE: egui::Vec2 = egui::vec2(360.0, 740.0);

    /// An iPhone screen inside its safe area, in points.
    const IPHONE: egui::Vec2 = egui::vec2(393.0, 759.0);
    /// About the length of a real https invite link.
    const LINK_CHARS: usize = 560;

    /// On a phone the whole window fits without scrolling: its last button is not clipped.
    #[test]
    fn fits_an_iphone_without_scrolling() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let mut state = AppState {
            invite_link: Some(format!(
                "https://chat.example.org/invite#{}",
                "a".repeat(LINK_CHARS)
            )),
            ..Default::default()
        };
        let mut view = AddContactView {
            open: true,
            ..Default::default()
        };
        let mut commands = Vec::new();
        let mut last_button = None;
        for _ in 0..4 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, IPHONE)),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| show(ui, &mut state, &mut view, &mut commands));
            output.textures_delta.clear();
            last_button = output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) if text.galley.text() == "New link" => {
                        Some((text.visual_bounding_rect(), clipped.clip_rect))
                    }
                    _ => None,
                });
        }
        let (rect, clip) = last_button.expect("\"New link\" is drawn");
        assert!(clip.contains_rect(rect), "{rect:?} is cut off by {clip:?}");
    }

    #[test]
    fn creates_an_invite_once_when_opened() {
        let ctx = egui::Context::default();
        let mut state = AppState::default();
        let mut view = AddContactView {
            open: true,
            ..Default::default()
        };
        let mut commands = Vec::new();
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, PHONE)),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| show(ui, &mut state, &mut view, &mut commands));
            output.textures_delta.clear();
        }
        assert!(matches!(commands.as_slice(), [Command::CreateInvite]));
    }
}
