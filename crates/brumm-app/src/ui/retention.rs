//! Disappearing messages (SPEC.md §6.8) in the UI: the chat header's timer button with our wish
//! for the chat, the default for 1:1 chats in the ☰ menu, and the text of a 1:1 retention line.
//! In a 1:1 chat the shorter of both sides' wishes applies; in groups the owner and admins decide.
//! A pick that deletes messages is confirmed first (`confirm.rs`).

mod confirm;

use brumm_core::{
    api::{Command, ConversationId, Direction, GroupStatus, Retention, RetentionView},
    retention::DirectChoices,
};
use egui::{Popup, PopupCloseBehavior, RichText, Sense, Vec2};

pub use confirm::Confirm;
use confirm::{Change, Scope};

use super::{icons, theme};
use crate::state::AppState;

const BUTTON_SIZE: f32 = 36.0;
const ICON_SIZE: f32 = 20.0;
const MENU_WIDTH: f32 = 240.0;

/// The line a 1:1 chat shows when its retention changes (incoming: the contact's wish decided).
pub fn line_text(direction: Direction, retention: Retention) -> String {
    retention.direct_line(direction == Direction::Incoming)
}

/// The header button and its menu; a pick becomes [`Command::SetRetention`].
pub fn header_button(
    ui: &mut egui::Ui,
    state: &AppState,
    conversation: ConversationId,
    confirm: &mut Confirm,
    commands: &mut Vec<Command>,
) {
    let Some(view) = state.retentions.get(&conversation).copied() else {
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
    let response = response.on_hover_text(summary(&view));
    let kind = ChatKind::of(state, &conversation);
    Popup::from_toggle_button_response(&response)
        .close_behavior(PopupCloseBehavior::CloseOnClick)
        .width(MENU_WIDTH)
        .show(|ui| {
            ui.set_min_width(MENU_WIDTH);
            ui.label(RichText::new(summary(&view)).strong());
            let pick = match kind {
                ChatKind::Direct => direct_choices(ui, &view, state.default_retention),
                ChatKind::Notes => direct_choices(ui, &view, Retention::Forever),
                ChatKind::Group { editable } => group_choices(ui, &view, editable),
            };
            if let Some(retention) = pick {
                let change = Change {
                    command: Command::SetRetention {
                        conversation,
                        retention,
                    },
                    before: view.effective,
                    after: kind.effective_after(retention, &view, state.default_retention),
                    scope: kind.scope(state, &conversation),
                };
                confirm.request(change, commands);
            }
        });
}

/// The ☰ menu entry: our default for 1:1 chats without a choice of their own.
pub fn default_submenu(
    ui: &mut egui::Ui,
    state: &AppState,
    confirm: &mut Confirm,
    commands: &mut Vec<Command>,
) {
    let current = state.default_retention;
    ui.menu_button("Delete messages after…", |ui| {
        ui.label(
            RichText::new("Default for chats with contacts")
                .small()
                .color(theme::MUTED_TEXT),
        );
        for choice in Retention::PRESETS {
            if ui
                .add(egui::Button::selectable(
                    choice == current,
                    choice_label(choice),
                ))
                .clicked()
            {
                if choice != current {
                    let change = Change {
                        command: Command::SetDefaultRetention { retention: choice },
                        before: current,
                        after: choice,
                        scope: Scope::Default,
                    };
                    confirm.request(change, commands);
                }
                ui.close();
            }
        }
    });
}

#[derive(Clone, Copy)]
enum ChatKind {
    Direct,
    Notes,
    Group { editable: bool },
}

impl ChatKind {
    fn of(state: &AppState, conversation: &ConversationId) -> Self {
        if let Some(group) = state.group(conversation) {
            return Self::Group {
                editable: group.status == GroupStatus::Active && group.is_admin(),
            };
        }
        if state.is_notes(conversation) {
            Self::Notes
        } else {
            Self::Direct
        }
    }

    /// How long the chat keeps messages once `pick` is our wish.
    fn effective_after(
        self,
        pick: Option<Retention>,
        view: &RetentionView,
        default: Retention,
    ) -> Retention {
        match self {
            Self::Direct => {
                let choices = DirectChoices {
                    mine: pick,
                    theirs: view.theirs,
                };
                choices.decide(default).effective
            }
            Self::Notes => pick.unwrap_or(Retention::Forever),
            Self::Group { .. } => pick.unwrap_or(view.effective),
        }
    }

    fn scope(self, state: &AppState, conversation: &ConversationId) -> Scope {
        match self {
            Self::Direct => {
                let name = state
                    .chat_contact(conversation)
                    .map_or_else(String::new, |contact| contact.display_name.clone());
                Scope::Contact(name)
            }
            Self::Notes => Scope::Notes,
            Self::Group { .. } => Scope::Group,
        }
    }
}

/// Our wish for a 1:1 chat or Notes: follow the default, or a preset. `Some(pick)` on a change.
fn direct_choices(
    ui: &mut egui::Ui,
    view: &RetentionView,
    default: Retention,
) -> Option<Option<Retention>> {
    let mut pick = None;
    let default_label = format!("Default ({})", default.label());
    if ui
        .add(egui::Button::selectable(view.mine.is_none(), default_label))
        .clicked()
        && view.mine.is_some()
    {
        pick = Some(None);
    }
    for choice in Retention::PRESETS {
        if ui
            .add(egui::Button::selectable(
                view.mine == Some(choice),
                choice_label(choice),
            ))
            .clicked()
            && view.mine != Some(choice)
        {
            pick = Some(Some(choice));
        }
    }
    let note = match view.theirs {
        Some(theirs) => format!("They want {}. The shorter applies.", theirs.label()),
        None => "The shorter of yours and theirs applies.".to_owned(),
    };
    ui.label(RichText::new(note).small().color(theme::MUTED_TEXT));
    pick
}

fn group_choices(
    ui: &mut egui::Ui,
    view: &RetentionView,
    editable: bool,
) -> Option<Option<Retention>> {
    let mut pick = None;
    for choice in Retention::PRESETS {
        let item = ui.add_enabled(
            editable,
            egui::Button::selectable(choice == view.effective, choice_label(choice)),
        );
        if item.clicked() && choice != view.effective {
            pick = Some(Some(choice));
        }
    }
    let note = if editable {
        "For everyone in this group"
    } else {
        "Only admins can change this"
    };
    ui.label(RichText::new(note).small().color(theme::MUTED_TEXT));
    pick
}

fn summary(view: &RetentionView) -> String {
    let what = match view.effective {
        Retention::Forever => "Messages are kept forever".to_owned(),
        effective => format!("Messages disappear after {}", effective.label()),
    };
    if view.by_them {
        format!("{what} (their choice)")
    } else {
        what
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
            "Messages now disappear after 1 week (your choice)"
        );
        assert_eq!(
            line_text(Direction::Incoming, Retention::Forever),
            "Messages are now kept forever (their choice)"
        );
        assert_eq!(choice_label(week), "After 1 week");
        assert_eq!(choice_label(Retention::Forever), "Never");
        let view = RetentionView {
            effective: week,
            mine: None,
            theirs: Some(week),
            by_them: true,
        };
        assert_eq!(
            summary(&view),
            "Messages disappear after 1 week (their choice)"
        );
    }

    #[test]
    fn a_pick_counts_both_sides() {
        let (day, week) = (Retention::PRESETS[0], Retention::PRESETS[1]);
        let view = RetentionView {
            effective: week,
            mine: None,
            theirs: Some(week),
            by_them: false,
        };
        let after = |kind: ChatKind, pick| kind.effective_after(pick, &view, Retention::DEFAULT);
        assert_eq!(after(ChatKind::Direct, Some(Retention::Forever)), week);
        assert_eq!(after(ChatKind::Direct, Some(day)), day);
        assert_eq!(after(ChatKind::Notes, None), Retention::Forever);
    }
}
