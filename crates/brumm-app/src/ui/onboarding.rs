//! First-run screen: create a new identity, restore one from a seed phrase, or link this
//! device to an identity that already runs on another device.

use brumm_core::api::Command;

use crate::ui::{qr::QrCache, theme};

/// The core gives up after 30 s for the endpoint plus 30 s for the relay; offer a retry after.
const LINK_RETRY_AFTER_S: f64 = 62.0;
const FORM_WIDTH: f32 = 380.0;
/// Side padding of the form when the screen is narrower than it.
const SCREEN_PADDING: f32 = 16.0;
/// How long the copy button reads "Copied" after a tap (a touch tap leaves no hover state).
const COPIED_FEEDBACK_S: f64 = 2.0;
const QR_SIZE: f32 = 220.0;
const TOP_SPACE: f32 = 48.0;
const TOP_SPACE_NARROW: f32 = 20.0;
const TITLE_SIZE: f32 = 48.0;
const TITLE_SIZE_NARROW: f32 = 38.0;
const TAB_HEIGHT: f32 = 36.0;
const SEED_ROWS: usize = 3;
/// 24 words wrap into more lines on a phone; show them all without scrolling the field.
const SEED_ROWS_NARROW: usize = 6;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum Mode {
    #[default]
    Create,
    Link,
    Restore,
}

#[derive(Default)]
pub struct OnboardingView {
    mode: Mode,
    display_name: String,
    seed_phrase: String,
    submitted: bool,
    linking_requested: bool,
    /// `ui.input().time` of the last `StartLinking`, to offer a retry if no ticket arrives.
    linking_since: f64,
    /// `ui.input().time` of the last "Copy link" tap.
    copied_at: Option<f64>,
    qr: QrCache,
}

impl OnboardingView {
    /// Re-enables the submit button after the core rejected the attempt.
    pub fn allow_retry(&mut self) {
        self.submitted = false;
    }
}

pub fn show(
    ui: &mut egui::Ui,
    view: &mut OnboardingView,
    link_ticket: Option<&str>,
    commands: &mut Vec<Command>,
) {
    egui::CentralPanel::default().show(ui, |ui| {
        let narrow = theme::is_narrow(ui.ctx());
        let form_width = FORM_WIDTH
            .min(ui.available_width() - SCREEN_PADDING * 2.0)
            .max(1.0);
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(if narrow { TOP_SPACE_NARROW } else { TOP_SPACE });
                ui.heading(
                    egui::RichText::new("Brumm")
                        .size(if narrow {
                            TITLE_SIZE_NARROW
                        } else {
                            TITLE_SIZE
                        })
                        .strong()
                        .color(theme::ACCENT_LIGHT),
                );
                ui.label(egui::RichText::new("free · secure · decentral").color(theme::MUTED_TEXT));
                ui.add_space(24.0);
                ui.allocate_ui(egui::vec2(form_width, 0.0), |ui| {
                    ui.set_width(form_width);
                    mode_tabs(ui, view);
                    ui.add_space(12.0);
                    match view.mode {
                        Mode::Create | Mode::Restore => identity_form(ui, view, narrow, commands),
                        Mode::Link => link_panel(ui, view, link_ticket, commands),
                    }
                });
            });
        });
    });
}

/// Three equal segments across the form, so they fit a phone and are easy to hit.
fn mode_tabs(ui: &mut egui::Ui, view: &mut OnboardingView) {
    const TABS: [(Mode, &str); 3] = [
        (Mode::Create, "I'm new"),
        (Mode::Link, "Link device"),
        (Mode::Restore, "Restore"),
    ];
    let gap = ui.spacing().item_spacing.x;
    let tab_width = (ui.available_width() - gap * (TABS.len() - 1) as f32) / TABS.len() as f32;
    ui.horizontal(|ui| {
        for (mode, label) in TABS {
            let tab = egui::Button::selectable(view.mode == mode, label)
                .truncate()
                .min_size(egui::vec2(tab_width, TAB_HEIGHT));
            if ui.add_sized([tab_width, TAB_HEIGHT], tab).clicked() {
                view.mode = mode;
            }
        }
    });
}

fn identity_form(
    ui: &mut egui::Ui,
    view: &mut OnboardingView,
    narrow: bool,
    commands: &mut Vec<Command>,
) {
    let restore = view.mode == Mode::Restore;
    ui.label("What should your contacts call you?");
    ui.add(
        egui::TextEdit::singleline(&mut view.display_name)
            .hint_text("display name")
            .desired_width(f32::INFINITY),
    );
    if restore {
        ui.label("Your 24-word seed phrase");
        ui.add(
            egui::TextEdit::multiline(&mut view.seed_phrase)
                .hint_text("word1 word2 …")
                .desired_rows(if narrow { SEED_ROWS_NARROW } else { SEED_ROWS })
                .desired_width(f32::INFINITY),
        );
        ui.label(egui::RichText::new("Restoring starts fresh: contacts and chats are not recovered. To keep them, link from a device you still have.").small().color(theme::MUTED_TEXT));
    }
    ui.add_space(8.0);
    let ready =
        !view.display_name.trim().is_empty() && (!restore || !view.seed_phrase.trim().is_empty());
    let label = if restore {
        "Restore identity"
    } else {
        "Let's go"
    };
    let button = ui.add_enabled(
        ready && !view.submitted,
        theme::primary_button(label)
            .min_size(egui::vec2(ui.available_width(), theme::TOUCH_BUTTON_HEIGHT)),
    );
    if button.clicked() {
        view.submitted = true;
        let display_name = view.display_name.trim().to_owned();
        commands.push(if restore {
            Command::RestoreIdentity {
                phrase: view.seed_phrase.clone(),
                display_name,
            }
        } else {
            Command::CreateIdentity { display_name }
        });
    }
    if view.submitted {
        ui.spinner();
    }
}

fn link_panel(
    ui: &mut egui::Ui,
    view: &mut OnboardingView,
    link_ticket: Option<&str>,
    commands: &mut Vec<Command>,
) {
    let now = ui.input(|input| input.time);
    if !view.linking_requested {
        view.linking_requested = true;
        view.linking_since = now;
        commands.push(Command::StartLinking);
    }
    ui.label("On your other device, open “Devices” > “Link a new device” and paste this link (or scan the code with a phone, later).");
    ui.add_space(8.0);
    let Some(link) = link_ticket else {
        // The link needs our relay address; without it the other device cannot dial us.
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label(
                egui::RichText::new("connecting to the brumm network…").color(theme::MUTED_TEXT),
            );
        });
        if now - view.linking_since > LINK_RETRY_AFTER_S && ui.button("Try again").clicked() {
            view.linking_requested = false;
        }
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs(1));
        return;
    };
    let qr_size = QR_SIZE.min(ui.available_width());
    ui.vertical_centered(|ui| {
        if let Some(texture) = view.qr.texture(ui.ctx(), link) {
            ui.add(
                egui::Image::from_texture(texture).fit_to_exact_size(egui::vec2(qr_size, qr_size)),
            );
        }
    });
    ui.add(egui::TextEdit::singleline(&mut link.to_owned()).desired_width(f32::INFINITY));
    let copied = view.copied_at.filter(|at| now - at < COPIED_FEEDBACK_S);
    let resp = ui.button(if copied.is_some() {
        "Copied"
    } else {
        "Copy link"
    });
    if resp.clicked() {
        ui.ctx().copy_text(link.to_owned());
        view.copied_at = Some(now);
    }
    if copied.is_some() {
        // Repaint to revert the label (the spinner below also keeps frames coming).
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_secs_f64(COPIED_FEEDBACK_S));
    }
    ui.horizontal_wrapped(|ui| {
        ui.spinner();
        ui.label(egui::RichText::new("waiting for your other device…").color(theme::MUTED_TEXT));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHONE: egui::Vec2 = egui::vec2(360.0, 740.0);

    /// Right edge of the frames and images painted for the onboarding screen.
    fn painted_right(view: &mut OnboardingView, link: Option<&str>) -> f32 {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let mut commands = Vec::new();
        let mut right = 0.0_f32;
        // The first frame measures; the second lays out with the measured sizes.
        for _ in 0..2 {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, PHONE)),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| show(ui, view, link, &mut commands));
            output.textures_delta.clear();
            right = output
                .shapes
                .iter()
                // Text may run past its field (a long link) and is clipped there; frames, buttons
                // and the QR code are not, so they show a form wider than the screen.
                .filter(|clipped| !matches!(clipped.shape, egui::Shape::Text(_)))
                .map(|clipped| clipped.shape.visual_bounding_rect())
                .filter(|rect| rect.is_finite())
                .fold(0.0, |right, rect| right.max(rect.right()));
        }
        right
    }

    #[test]
    fn every_mode_fits_a_phone() {
        let link = "brumm://link/".to_owned() + &"a".repeat(200);
        for mode in [Mode::Create, Mode::Link, Mode::Restore] {
            let mut view = OnboardingView {
                mode,
                ..Default::default()
            };
            let right = painted_right(&mut view, Some(&link));
            assert!(
                right <= PHONE.x,
                "{right} px wide in a {} px screen",
                PHONE.x
            );
        }
    }
}
