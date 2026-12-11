//! Edit mode of the composer (Telegram style): the text of one of our own messages moves into the
//! composer, a banner above it names what is edited, and saving sends `Command::EditMessage`.
//! The draft that was being written is set aside and comes back when the edit ends.
//! Replying shares the banner: [`Replying`] names the quoted message above the composer.

use brumm_core::{api::ConversationId, wire::MessageId};
use egui::{Rect, Sense, Vec2};

use crate::ui::{icons, theme};

const BANNER_ICON_SIZE: f32 = 22.0;
const BANNER_CLOSE_SIZE: f32 = 28.0;
const BANNER_BAR_WIDTH: f32 = 2.0;
const BANNER_GAP: f32 = 8.0;
const BANNER_VERTICAL_PADDING: f32 = 4.0;
/// The preview of the original text is one line, cut after this many characters.
const PREVIEW_CHARS: usize = 120;
const TITLE: &str = "Edit message";

pub struct Editing {
    pub conversation: ConversationId,
    pub id: MessageId,
    original: String,
    /// What was in the composer before the edit started.
    restore_draft: String,
    /// The caret still has to move to the end of the text.
    pub place_caret: bool,
}

impl Editing {
    /// Moves `original` into `draft` and sets the previous draft aside.
    pub fn start(
        conversation: ConversationId,
        id: MessageId,
        original: String,
        draft: &mut String,
    ) -> Self {
        let restore_draft = std::mem::replace(draft, original.clone());
        Self {
            conversation,
            id,
            original,
            restore_draft,
            place_caret: true,
        }
    }

    /// Ends the edit (saved or not): the previous draft is back.
    pub fn cancel(self, draft: &mut String) {
        *draft = self.restore_draft;
    }

    pub fn is_unchanged(&self, draft: &str) -> bool {
        draft.trim() == self.original.trim()
    }
}

/// The message the next sent text answers.
pub struct Replying {
    pub conversation: ConversationId,
    pub id: MessageId,
    pub author: String,
    /// First line of the quoted message, or its file name.
    pub snippet: String,
}

/// The banner above the composer while editing. Returns whether ✕ was clicked.
pub fn edit_banner(ui: &mut egui::Ui, editing: &Editing) -> bool {
    banner(ui, icons::pencil, TITLE, &editing.original)
}

/// The banner above the composer while replying. Returns whether ✕ was clicked.
pub fn reply_banner(ui: &mut egui::Ui, replying: &Replying) -> bool {
    banner(
        ui,
        icons::reply,
        &format!("Reply to {}", replying.author),
        &replying.snippet,
    )
}

fn banner(
    ui: &mut egui::Ui,
    icon: fn(&egui::Painter, Rect, egui::Color32),
    title: &str,
    original: &str,
) -> bool {
    let mut closed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = BANNER_GAP;
        let (icon_rect, _) = ui.allocate_exact_size(Vec2::splat(BANNER_ICON_SIZE), Sense::hover());
        icon(ui.painter(), icon_rect, theme::ACCENT);
        let text_height = ui.available_height().max(0.0);
        let (bar_rect, _) = ui.allocate_exact_size(
            Vec2::new(BANNER_BAR_WIDTH, text_height.max(BANNER_ICON_SIZE)),
            Sense::hover(),
        );
        ui.painter().rect_filled(bar_rect, 1.0, theme::ACCENT);
        ui.vertical(|ui| {
            ui.add_space(BANNER_VERTICAL_PADDING);
            ui.label(
                egui::RichText::new(title)
                    .small()
                    .strong()
                    .color(theme::ACCENT),
            );
            ui.add(
                egui::Label::new(
                    egui::RichText::new(preview(original))
                        .small()
                        .color(theme::MUTED_TEXT),
                )
                .truncate(),
            );
            ui.add_space(BANNER_VERTICAL_PADDING);
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let (rect, response) =
                ui.allocate_exact_size(Vec2::splat(BANNER_CLOSE_SIZE), Sense::click());
            let color = if response.hovered() {
                theme::TEXT
            } else {
                theme::MUTED_TEXT
            };
            icons::close(
                ui.painter(),
                Rect::from_center_size(rect.center(), Vec2::splat(BANNER_ICON_SIZE * 0.7)),
                color,
            );
            closed = response.on_hover_text("Cancel (Esc)").clicked();
        });
    });
    closed
}

/// First line of the original, cut to [`PREVIEW_CHARS`].
fn preview(text: &str) -> String {
    let first_line = text.lines().next().unwrap_or_default();
    let mut shown: String = first_line.chars().take(PREVIEW_CHARS).collect();
    if shown.chars().count() < first_line.chars().count() || text.lines().nth(1).is_some() {
        shown.push('…');
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONVERSATION: ConversationId = ConversationId::Direct([1; 32]);

    #[test]
    fn starting_sets_the_draft_aside_and_cancel_restores_it() {
        let mut draft = "half written".to_owned();
        let editing = Editing::start(CONVERSATION, [7; 16], "sent text".into(), &mut draft);
        assert_eq!(draft, "sent text");
        assert!(editing.is_unchanged("  sent text "));
        assert!(!editing.is_unchanged("sent text!"));
        editing.cancel(&mut draft);
        assert_eq!(draft, "half written");
    }

    #[test]
    fn the_preview_is_one_short_line() {
        assert_eq!(preview("one line"), "one line");
        assert_eq!(preview("first\nsecond"), "first…");
        assert_eq!(
            preview(&"x".repeat(PREVIEW_CHARS + 5)),
            format!("{}…", "x".repeat(PREVIEW_CHARS))
        );
    }
}
