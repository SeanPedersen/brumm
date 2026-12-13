//! "Share a contact" dialog: picks one of our contacts to send as a card into a 1:1 chat. The
//! chat's peer can then ask that contact to connect (SPEC.md §5.2).

use brumm_core::api::{Command, ConversationId};

use crate::{state::AppState, ui::theme};

const WINDOW_WIDTH: f32 = 360.0;

#[derive(Default)]
pub struct ShareContactView {
    /// The chat the card goes to, while the dialog is open.
    target: Option<ConversationId>,
}

impl ShareContactView {
    pub fn open(&mut self, conversation: ConversationId) {
        self.target = Some(conversation);
    }
}

pub fn show(
    ui: &mut egui::Ui,
    state: &AppState,
    view: &mut ShareContactView,
    commands: &mut Vec<Command>,
) {
    let Some(conversation @ ConversationId::Direct(peer)) = view.target else {
        return;
    };
    let me = state.profile.as_ref().map(|profile| profile.user_key);
    let peer_name = state
        .contacts
        .iter()
        .find(|contact| contact.user_key == peer)
        .map_or("them", |contact| contact.display_name.as_str());
    let mut open = true;
    let mut shared = false;
    theme::dialog("Share a contact", ui.ctx(), WINDOW_WIDTH)
        .open(&mut open)
        .show(ui.ctx(), |ui| {
            ui.label(
                egui::RichText::new(format!(
                    "{peer_name} gets a contact card and can ask that person to connect."
                ))
                .small()
                .color(theme::MUTED_TEXT),
            );
            let candidates: Vec<_> = state
                .contacts
                .iter()
                .filter(|contact| contact.user_key != peer && Some(contact.user_key) != me)
                .collect();
            if candidates.is_empty() {
                ui.label("No other contacts to share yet.");
                return;
            }
            theme::dialog_scroll(ui.ctx()).show(ui, |ui| {
                let size = egui::vec2(ui.available_width(), theme::TOUCH_BUTTON_HEIGHT);
                for contact in candidates {
                    if ui
                        .add(egui::Button::new(&contact.display_name).min_size(size))
                        .clicked()
                    {
                        commands.push(Command::ShareContact {
                            conversation,
                            contact: contact.user_key,
                        });
                        shared = true;
                    }
                }
            });
        });
    if !open || shared {
        view.target = None;
    }
}
