//! The warning before a disappearing-messages setting gets shorter: that deletes the messages
//! older than the new time, at once and for good. Changes that delete nothing go straight through.

use brumm_core::api::{Command, Retention};
use egui::RichText;

use crate::ui::theme;

const DIALOG_WIDTH: f32 = 340.0;

/// Whose messages a change deletes.
pub enum Scope {
    /// Our default for 1:1 chats.
    Default,
    /// A 1:1 chat with this contact.
    Contact(String),
    Notes,
    Group,
}

/// A picked setting: what it sends, and how long messages are kept before and after it.
pub struct Change {
    pub command: Command,
    pub before: Retention,
    pub after: Retention,
    pub scope: Scope,
}

/// The change waiting for the user's confirmation, if any.
#[derive(Default)]
pub struct Confirm {
    pending: Option<Change>,
}

impl Confirm {
    pub fn is_open(&self) -> bool {
        self.pending.is_some()
    }

    /// Sends the change, or holds it back for the dialog if it would delete messages.
    pub fn request(&mut self, change: Change, commands: &mut Vec<Command>) {
        if change.after.is_shorter_than(change.before) {
            self.pending = Some(change);
            return;
        }
        commands.push(change.command);
    }

    pub fn show(&mut self, ctx: &egui::Context, commands: &mut Vec<Command>) {
        let Some(change) = &self.pending else {
            return;
        };
        let (mut confirmed, mut cancelled) = (false, false);
        egui::Modal::new(egui::Id::unique("retention_confirm")).show(ctx, |ui| {
            ui.set_width(theme::modal_width(ui.ctx(), DIALOG_WIDTH));
            ui.heading("Delete older messages?");
            ui.add_space(8.0);
            ui.label(warning(&change.scope, change.after));
            ui.add_space(4.0);
            ui.label(RichText::new("This can't be undone.").color(theme::DANGER));
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    confirmed = ui.add(theme::danger_button("Delete messages")).clicked();
                    cancelled = ui.button("Cancel").clicked();
                });
            });
        });
        if confirmed {
            commands.extend(self.pending.take().map(|change| change.command));
        } else if cancelled || ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.pending = None;
        }
    }
}

fn warning(scope: &Scope, after: Retention) -> String {
    let age = after.label();
    match scope {
        Scope::Default => format!(
            "In chats with contacts that use the default, messages older than {age} are deleted, \
             on your devices and theirs."
        ),
        Scope::Contact(name) => {
            format!("Messages older than {age} are deleted on your devices and {name}'s.")
        }
        Scope::Notes => format!("Notes older than {age} are deleted on all your devices."),
        Scope::Group => {
            format!("Messages older than {age} are deleted for everyone in this group.")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(before: Retention, after: Retention) -> Change {
        Change {
            command: Command::SetDefaultRetention { retention: after },
            before,
            after,
            scope: Scope::Default,
        }
    }

    #[test]
    fn only_a_shorter_time_asks_first() {
        let week = Retention::PRESETS[1];
        for (before, after, asks) in [
            (Retention::Forever, week, true),
            (Retention::DEFAULT, week, true),
            (week, Retention::DEFAULT, false),
            (week, Retention::Forever, false),
            (week, week, false),
        ] {
            let (mut confirm, mut commands) = (Confirm::default(), Vec::new());
            confirm.request(change(before, after), &mut commands);
            assert_eq!(confirm.is_open(), asks, "{before:?} → {after:?}");
            assert_eq!(commands.is_empty(), asks, "{before:?} → {after:?}");
        }
    }

    #[test]
    fn escape_drops_the_held_change() {
        let ctx = egui::Context::default();
        let (mut confirm, mut commands) = (Confirm::default(), Vec::new());
        confirm.request(
            change(Retention::Forever, Retention::DEFAULT),
            &mut commands,
        );
        let escape = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Default::default(),
        };
        for events in [Vec::new(), vec![escape]] {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| confirm.show(ui.ctx(), &mut commands));
            output.textures_delta.clear();
        }
        assert!(!confirm.is_open());
        assert!(commands.is_empty());
    }
}
