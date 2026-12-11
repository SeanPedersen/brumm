//! Disappearing messages in the chat header (SPEC.md §6.8): a timer button that opens the
//! choices for how long the chat keeps its messages, and the text of a setting line in a 1:1 chat.
//! The setting applies to everyone in the chat; in groups only the owner and admins change it.

use brumm_core::api::{Command, ConversationId, Direction, GroupStatus, Retention};
use egui::{Popup, PopupCloseBehavior, RichText, Sense, Vec2};

use super::{icons, theme};
use crate::state::AppState;

const BUTTON_SIZE: f32 = 36.0;
const ICON_SIZE: f32 = 20.0;
const MENU_WIDTH: f32 = 200.0;
const OWN_AUTHOR: &str = "You";

/// The text of a setting line: ours names us, the other side's does not need a name.
pub fn line_text(direction: Direction, retention: Retention) -> String {
    let author = (direction == Direction::Outgoing).then_some(OWN_AUTHOR);
    retention.change_line(author)
}

/// The header button and its menu; a pick becomes [`Command::SetRetention`].
pub fn header_button(
    ui: &mut egui::Ui,
    state: &AppState,
    conversation: ConversationId,
    commands: &mut Vec<Command>,
) {
    let Some(current) = state.retentions.get(&conversation).copied() else {
        return;
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(BUTTON_SIZE), Sense::click());
    if response.hovered() {
        ui.painter()
            .circle_filled(rect.center(), BUTTON_SIZE / 2.0, theme::ROW_HOVER);
        ui.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let color = if response.hovered() {
        theme::ACCENT_LIGHT
    } else {
        theme::MUTED_TEXT
    };
    let icon = egui::Rect::from_center_size(rect.center(), Vec2::splat(ICON_SIZE));
    icons::clock(ui.painter(), icon, color);
    let response = response.on_hover_text(summary(current));
    let editable = may_change(state, &conversation);
    Popup::from_toggle_button_response(&response)
        .close_behavior(PopupCloseBehavior::CloseOnClick)
        .width(MENU_WIDTH)
        .show(|ui| {
            ui.set_min_width(MENU_WIDTH);
            ui.label(RichText::new("Delete messages").strong());
            for choice in Retention::PRESETS {
                let item = ui.add_enabled(
                    editable,
                    egui::Button::selectable(choice == current, choice_label(choice)),
                );
                if item.clicked() && choice != current {
                    commands.push(Command::SetRetention {
                        conversation,
                        retention: choice,
                    });
                }
            }
            let note = if editable {
                "For everyone in this chat"
            } else {
                "Only admins can change this"
            };
            ui.label(RichText::new(note).small().color(theme::MUTED_TEXT));
        });
}

/// Groups: owner and admins of a group we are still in. 1:1 chats and Notes: either side.
fn may_change(state: &AppState, conversation: &ConversationId) -> bool {
    state.group(conversation).is_none_or(|group| {
        group.status == GroupStatus::Active && group.is_admin()
    })
}

fn summary(retention: Retention) -> String {
    match retention {
        Retention::Forever => "Messages are kept forever".to_owned(),
        Retention::Days(_) => format!("Messages disappear after {}", retention.label()),
    }
}

fn choice_label(retention: Retention) -> String {
    match retention {
        Retention::Forever => "Never".to_owned(),
        Retention::Days(_) => format!("After {}", retention.label()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_and_choices_read_well() {
        let week = Retention::PRESETS[1];
        assert_eq!(
            line_text(Direction::Outgoing, week),
            "You set messages to disappear after 1 week"
        );
        assert_eq!(
            line_text(Direction::Incoming, Retention::Forever),
            "Messages are now kept forever"
        );
        assert_eq!(choice_label(week), "After 1 week");
        assert_eq!(choice_label(Retention::Forever), "Never");
        assert_eq!(summary(Retention::DEFAULT), "Messages disappear after 2 weeks");
    }
}
