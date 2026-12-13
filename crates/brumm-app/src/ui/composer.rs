//! Message composer: attach button, a one-line pill that grows with its content (Shift+Enter adds
//! a line), an emoji picker and a send icon whose hit area is the whole strip right of the pill
//! (easy to hit with a thumb). Enter sends too, except on touch devices.
//! A draft over the text limit is kept and not sent; a notice above the pill says why.
//! Editing a sent message reuses the pill (see `editing.rs`): a banner above it, a check mark as
//! the button, Enter saves, Esc cancels. ↑ in an empty composer edits the last own text message.
//! With an empty draft (desktop) the send button is a microphone: hold it to record a voice
//! message (`voice/`); the pill makes way for the recording strip meanwhile.

use brumm_core::{
    api::{Command, ConversationId},
    wire::{MAX_TEXT_BYTES, MessageId},
};
use egui::{
    Rect, Sense, Vec2,
    text::{CCursor, CCursorRange},
};

use crate::{
    touch,
    ui::{
        editing::{self, Editing, Replying},
        emoji,
        files::{FileDialogs, format_size},
        icons, theme,
        voice::VoiceUi,
    },
    web_clipboard, web_ime,
};

const PILL_MIN_HEIGHT: f32 = 44.0;
const PILL_MAX_TEXT_HEIGHT: f32 = 140.0;
const ATTACH_BUTTON_WIDTH: f32 = ICON_SIZE;
const ATTACH_GAP: f32 = 6.0;
const ICON_SIZE: f32 = 24.0;
/// Same width as the microphone it alternates with, so the pill does not jump.
const SEND_COLUMN_WIDTH: f32 = 40.0;
const SEND_ICON_SIZE: f32 = 24.0;
const EMOJI_BUTTON_SIZE: f32 = 32.0;

pub struct Composer<'a> {
    pub conversation: ConversationId,
    pub draft: &'a mut String,
    pub dialogs: &'a FileDialogs,
    /// Set after switching chats until the input actually holds focus, so typing can start
    /// immediately even if the click that opened the chat takes focus away on the same frame.
    pub grab_focus: bool,
    /// The message being edited, if any.
    pub editing: &'a mut Option<Editing>,
    /// The message the next text answers, if any.
    pub replying: &'a mut Option<Replying>,
    /// The newest own text message of this chat: what ↑ edits.
    pub last_own_text: Option<(MessageId, &'a str)>,
    /// Voice recording; `None` leaves the composer text-only.
    pub voice: Option<&'a mut VoiceUi>,
    /// A call holds the microphone: recording is refused.
    pub call_active: bool,
    /// A 1:1 chat: the attach button also offers to share a contact.
    pub can_share_contact: bool,
}

pub struct Output {
    /// Whether the input already held keyboard focus when the frame began.
    pub had_focus: bool,
    /// ↑ started an edit of this message: the chat scrolls to it.
    pub edit_started: Option<MessageId>,
    /// "Contact…" was chosen in the attach menu.
    pub share_contact: bool,
}

pub fn show(ui: &mut egui::Ui, composer: Composer, commands: &mut Vec<Command>) -> Output {
    let Composer {
        conversation,
        draft,
        dialogs,
        grab_focus,
        editing,
        replying,
        last_own_text,
        voice,
        call_active,
        can_share_contact,
    } = composer;
    let input_id = ui.make_persistent_id(("composer", conversation));
    let had_focus = ui.memory(|memory| memory.has_focus(input_id));
    // On touch devices Enter belongs to the text field (newline); the send button sends.
    let enter_sends = !touch::is_touch_device(ui.ctx());
    let enter_pressed = had_focus
        && enter_sends
        && ui.input_mut(|input| {
            !input.modifiers.shift && input.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
        });
    if grab_focus {
        ui.memory_mut(|memory| memory.request_focus(input_id));
    }
    let mut edit_started = None;
    if had_focus
        && editing.is_some()
        && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        && let Some(editing) = editing.take()
    {
        editing.cancel(draft);
    }
    if had_focus
        && editing.is_none()
        && replying.is_some()
        && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
    {
        *replying = None;
    }
    if had_focus
        && editing.is_none()
        && draft.is_empty()
        && let Some((id, text)) = last_own_text
        && ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowUp))
    {
        *editing = Some(Editing::start(conversation, id, text.to_owned(), draft));
        *replying = None;
        edit_started = Some(id);
    }
    if let Some(active) = editing.as_mut()
        && std::mem::take(&mut active.place_caret)
    {
        place_caret_at_end(ui.ctx(), input_id, draft);
        ui.memory_mut(|memory| memory.request_focus(input_id));
    }
    if editing
        .as_ref()
        .is_some_and(|active| editing::edit_banner(ui, active))
        && let Some(editing) = editing.take()
    {
        editing.cancel(draft);
    }
    if replying
        .as_ref()
        .is_some_and(|active| editing::reply_banner(ui, active))
    {
        *replying = None;
    }

    let text_len = draft.trim().len();
    let sendable = is_sendable(text_len);
    if text_len > MAX_TEXT_BYTES {
        ui.label(
            egui::RichText::new(format!(
                "Too long to send: {} of {}. Send it as a file instead.",
                format_size(text_len),
                format_size(MAX_TEXT_BYTES)
            ))
            .small()
            .color(theme::DANGER),
        );
    }
    if let Some(notice) = voice.as_deref().and_then(VoiceUi::notice) {
        ui.label(egui::RichText::new(notice).small().color(theme::MUTED_TEXT));
    }
    let recording = voice
        .as_deref()
        .is_some_and(|voice| voice.is_recording(conversation));
    let shows_mic =
        VoiceUi::SUPPORTED && (recording || (draft.trim().is_empty() && editing.is_none()));
    let mut send_clicked = false;
    let mut share_contact = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = ATTACH_GAP;
        if !recording {
            let attach = attach_button(ui);
            #[cfg(test)]
            tests::ATTACH_RECT.with(|cell| cell.set(Some(attach.rect)));
            if !can_share_contact {
                if attach.clicked() {
                    dialogs.pick_attachment(ui.ctx(), conversation);
                }
            } else {
                egui::Popup::menu(&attach).show(|ui| {
                    if ui.button("File or photo…").clicked() {
                        dialogs.pick_attachment(ui.ctx(), conversation);
                    }
                    if ui.button("Contact…").clicked() {
                        share_contact = true;
                    }
                });
            }
        }
        // Right-to-left: the send button takes its space first, the pill fills the rest. A
        // hand-computed width would overflow and fight the sidebar resize.
        ui.with_layout(
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| match voice.filter(|_| shows_mic) {
                Some(voice) => {
                    ui.data_mut(|data| data.insert_temp(send_hit_id(input_id), None::<Rect>));
                    voice.mic_button(ui, conversation, call_active);
                    if recording {
                        voice.recording_strip(ui);
                    } else {
                        pill(ui, input_id, draft);
                    }
                }
                None => {
                    let column = reserve_send_column(ui);
                    pill(ui, input_id, draft);
                    send_clicked = send_button(ui, input_id, column, sendable, editing.is_some());
                }
            },
        );
    });

    let submitted = enter_pressed || send_clicked;
    if submitted && let Some(active) = editing.as_ref() {
        let unchanged = active.is_unchanged(draft);
        if unchanged || sendable {
            if !unchanged {
                commands.push(Command::EditMessage {
                    conversation: active.conversation,
                    id: active.id,
                    text: draft.trim().to_owned(),
                });
            }
            if let Some(active) = editing.take() {
                active.cancel(draft);
            }
            ui.memory_mut(|memory| memory.request_focus(input_id));
        }
    } else if submitted && sendable {
        let text = draft.trim().to_owned();
        commands.push(match replying.take() {
            Some(target) => Command::SendReply {
                conversation,
                text,
                reply_to: target.id,
            },
            None => Command::SendText {
                conversation,
                text,
                id: None,
            },
        });
        draft.clear();
        keep_focus(ui.ctx(), input_id);
    }
    Output {
        had_focus,
        edit_started,
        share_contact,
    }
}

fn place_caret_at_end(ctx: &egui::Context, input_id: egui::Id, text: &str) {
    let mut state = egui::TextEdit::load_state(ctx, input_id).unwrap_or_default();
    let end = CCursor::new(text.chars().count());
    state.cursor.set_char_range(Some(CCursorRange::one(end)));
    state.store(ctx, input_id);
}

fn pill(ui: &mut egui::Ui, input_id: egui::Id, draft: &mut String) {
    let width = ui.available_width();
    egui::Frame::new()
        .fill(theme::INPUT_BG)
        .corner_radius(theme::INPUT_RADIUS)
        .inner_margin(egui::Margin {
            left: 18,
            right: 6,
            top: 0,
            bottom: 0,
        })
        .show(ui, |ui| {
            ui.set_width(width - 24.0);
            ui.set_min_height(PILL_MIN_HEIGHT);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (emoji_rect, emoji_button) =
                    ui.allocate_exact_size(Vec2::splat(EMOJI_BUTTON_SIZE), Sense::click());
                let emoji_color = if emoji_button.hovered() {
                    theme::TEXT
                } else {
                    theme::MUTED_TEXT
                };
                icons::smiley(
                    ui.painter(),
                    Rect::from_center_size(emoji_rect.center(), Vec2::splat(ICON_SIZE)),
                    emoji_color,
                );
                if let Some(chosen) = emoji::picker(&emoji_button) {
                    emoji::insert_at_cursor(ui.ctx(), input_id, draft, chosen);
                    ui.memory_mut(|memory| memory.request_focus(input_id));
                }
                // Vertical padding that makes one text line exactly fill the pill's minimum height.
                let line_height = ui.text_style_height(&egui::TextStyle::Body);
                let text_margin = ((PILL_MIN_HEIGHT - line_height) / 2.0).floor() as i8;
                // An explicit height budget: inside a horizontal row the available height is a single
                // line, which would make the input scroll instead of grow.
                let mut budget = ui.available_rect_before_wrap();
                budget.max.y = budget.min.y + PILL_MAX_TEXT_HEIGHT;
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(budget)
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                    |ui| {
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                let tapping_send = tapping_send(ui.ctx(), input_id);
                                let surrender = keep_focus_for_send_tap(ui.ctx(), tapping_send);
                                let output = egui::TextEdit::multiline(draft)
                                    .id(input_id)
                                    .hint_text("Write a message…")
                                    .desired_rows(1)
                                    .frame(
                                        egui::Frame::new()
                                            .inner_margin(egui::Margin::symmetric(0, text_margin)),
                                    )
                                    .desired_width(f32::INFINITY)
                                    .show(ui);
                                restore_surrender_focus(ui.ctx(), surrender);
                                touch::composer_input_at(ui.ctx(), output.response.rect);
                                if output.response.has_focus() {
                                    let cursor = output
                                        .cursor_range
                                        .map_or(usize::MAX, |range| range.primary.index.into());
                                    web_ime::mirror_composer(draft, cursor);
                                }
                                paste_menu(&output.response, input_id);
                                if let Some(text) = web_clipboard::take() {
                                    emoji::insert_at_cursor(ui.ctx(), input_id, draft, &text);
                                }
                            });
                    },
                );
            });
        });
}

/// Gives the input focus after the send button or Enter acted on it. `request_focus` also
/// interrupts IME composition, which makes the platform layer switch the IME off and on again; on
/// iOS that hides and re-shows the keyboard. So on touch devices an input that still holds focus
/// is left alone (see `keep_focus_for_send_tap`).
fn keep_focus(ctx: &egui::Context, input_id: egui::Id) {
    let focused = ctx.memory(|memory| memory.has_focus(input_id));
    if focused && touch::is_touch_device(ctx) {
        return;
    }
    ctx.memory_mut(|memory| memory.request_focus(input_id));
}

/// egui temp data: where the send button's hit area was drawn last frame (absent without one).
fn send_hit_id(input_id: egui::Id) -> egui::Id {
    input_id.with("send_hit")
}

/// Whether a click or press this frame lands on the send button. The button is laid out after the
/// pill, so its rect from the previous frame is the one that applies to this frame's input.
fn tapping_send(ctx: &egui::Context, input_id: egui::Id) -> bool {
    let Some(hit) = ctx.data(|data| data.get_temp::<Option<Rect>>(send_hit_id(input_id)).flatten()) else {
        return false;
    };
    ctx.input(|input| {
        let pointer = &input.pointer;
        (pointer.any_click() || pointer.any_pressed())
            && pointer.interact_pos().is_some_and(|pos| hit.contains(pos))
    })
}

/// egui withdraws focus from a text field during the very frame in which a click lands on another
/// widget. A tap delivers press and release together, so the field would be unfocused for one frame
/// (the send button asks for focus back only later in that frame): egui then reports no IME, the
/// platform layer switches the IME off and on again, and on iOS the keyboard hides and re-shows.
/// For a tap on the send button the field must keep focus throughout, so withdrawal is switched
/// off for just that frame. Returns the previous setting for `restore_surrender_focus`.
fn keep_focus_for_send_tap(
    ctx: &egui::Context,
    tapping_send: bool,
) -> Option<egui::SurrenderFocusOn> {
    tapping_send.then(|| {
        ctx.options_mut(|options| {
            std::mem::replace(
                &mut options.input_options.surrender_focus_on,
                egui::SurrenderFocusOn::Never,
            )
        })
    })
}

fn restore_surrender_focus(
    ctx: &egui::Context,
    previous: Option<egui::SurrenderFocusOn>,
) {
    if let Some(previous) = previous {
        ctx.options_mut(|options| options.input_options.surrender_focus_on = previous);
    }
}

/// Marker in egui's temp data: the user chose "Paste" in the input's context menu.
pub fn paste_menu_requested_id() -> egui::Id {
    egui::Id::NULL.with("composer_paste_requested")
}

/// Right-click menu of the input. Paste is resolved in the main screen, which can also send copied files.
fn paste_menu(response: &egui::Response, input_id: egui::Id) {
    if cfg!(target_family = "wasm") && touch::is_touch_device(&response.ctx) {
        return; // `touch.rs` reads the clipboard on a long press
    }
    response.context_menu(|ui| {
        if ui.button("Paste").clicked() {
            web_clipboard::request(ui.ctx());
            ui.data_mut(|data| data.insert_temp(paste_menu_requested_id(), true));
            ui.memory_mut(|memory| memory.request_focus(input_id));
            ui.ctx().request_repaint();
            ui.close();
        }
    });
}

/// Paperclip button: narrow, but as tall as the input pill so the icon is centered on it.
fn attach_button(ui: &mut egui::Ui) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(ATTACH_BUTTON_WIDTH, PILL_MIN_HEIGHT),
        Sense::click(),
    );
    let color = if response.hovered() {
        theme::TEXT
    } else {
        theme::MUTED_TEXT
    };
    icons::paperclip(
        ui.painter(),
        Rect::from_center_size(rect.center(), Vec2::splat(ICON_SIZE)),
        color,
    );
    response.on_hover_text("Send a file or a contact")
}

/// The core refuses empty or over-limit text; checking first keeps the draft instead of losing it.
fn is_sendable(trimmed_len: usize) -> bool {
    trimmed_len > 0 && trimmed_len <= MAX_TEXT_BYTES
}

/// Reserves the send column right of the pill. Its hit area is only known once the pill (which
/// grows with its lines) is laid out, see `send_button`.
fn reserve_send_column(ui: &mut egui::Ui) -> Rect {
    ui.allocate_exact_size(
        Vec2::new(SEND_COLUMN_WIDTH, PILL_MIN_HEIGHT),
        Sense::hover(),
    )
    .0
}

/// Bare send icon (Telegram style), accent-colored once there is text to send. The click target is
/// the reserved column widened over the gap to the pill and stretched to the row's full height.
/// Clicking keeps the input focused, so the on-screen keyboard stays open on phones.
fn send_button(
    ui: &mut egui::Ui,
    input_id: egui::Id,
    column: Rect,
    active: bool,
    saving_edit: bool,
) -> bool {
    let row = ui.min_rect();
    let hit = Rect::from_x_y_ranges(column.min.x - ATTACH_GAP..=column.max.x, row.y_range());
    let response = ui.interact(hit, input_id.with("send"), Sense::click());
    touch::send_button_at(ui.ctx(), hit);
    ui.data_mut(|data| data.insert_temp(send_hit_id(input_id), Some(hit)));
    // Pressing the button must not move keyboard focus to it (or the keyboard would close).
    // On touch devices the tap never reaches egui: a DOM overlay takes it (see `touch.rs`).
    let tapped = touch::take_send_tap();
    if response.is_pointer_button_down_on() || response.clicked() || tapped {
        keep_focus(ui.ctx(), input_id);
    }
    let icon_color = match (active, response.hovered()) {
        (true, true) => theme::ACCENT_LIGHT,
        (true, false) => theme::ACCENT,
        (false, _) => theme::MUTED_TEXT,
    };
    // Centered on the row like the attach and emoji icons, also while the pill grows.
    let icon_center = egui::pos2(column.center().x, row.center().y);
    let icon_rect = Rect::from_center_size(icon_center, Vec2::splat(SEND_ICON_SIZE));
    if saving_edit {
        icons::check(ui.painter(), icon_rect, icon_color);
    } else {
        icons::send_plane(ui.painter(), icon_rect, icon_color);
    }
    let sent = (response.clicked() || tapped) && active;
    if active {
        response.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    sent
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn over_limit_or_empty_text_is_not_sendable() {
        assert!(!is_sendable(0));
        assert!(is_sendable(MAX_TEXT_BYTES));
        assert!(!is_sendable(MAX_TEXT_BYTES + 1));
    }

    thread_local! {
        pub(super) static ATTACH_RECT: std::cell::Cell<Option<egui::Rect>> =
            const { std::cell::Cell::new(None) };
    }

    const PHONE: egui::Vec2 = egui::vec2(360.0, 740.0);

    /// Taps the attach button of a 1:1 chat's composer on a phone, like iOS reports a tap
    /// (touch, then press and release), and returns where "Contact…" is drawn, if it is.
    fn contact_entry_after_tap() -> Option<egui::Rect> {
        let ctx = egui::Context::default();
        crate::ui::theme::apply(&ctx);
        let dialogs = FileDialogs::default();
        let mut draft = String::new();
        let mut editing = None;
        let mut replying = None;
        let mut entry = None;
        for frame in 0..6 {
            let tap = ATTACH_RECT.with(std::cell::Cell::get).map(|rect| rect.center());
            let events = match (frame, tap) {
                (2, Some(pos)) => vec![
                    egui::Event::Touch {
                        device_id: egui::TouchDeviceId(0),
                        id: egui::TouchId(0),
                        phase: egui::TouchPhase::Start,
                        pos,
                        force: None,
                    },
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: Default::default(),
                    },
                ],
                (3, Some(pos)) => vec![
                    egui::Event::Touch {
                        device_id: egui::TouchDeviceId(0),
                        id: egui::TouchId(0),
                        phase: egui::TouchPhase::End,
                        pos,
                        force: None,
                    },
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: Default::default(),
                    },
                    egui::Event::PointerGone,
                ],
                _ => Vec::new(),
            };
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, PHONE)),
                events,
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                let mut commands = Vec::new();
                egui::Panel::bottom("composer").show(ui, |ui| {
                    let composer = Composer {
                        conversation: ConversationId::Direct([1; 32]),
                        draft: &mut draft,
                        dialogs: &dialogs,
                        grab_focus: false,
                        editing: &mut editing,
                        replying: &mut replying,
                        last_own_text: None,
                        voice: None,
                        call_active: false,
                        can_share_contact: true,
                    };
                    show(ui, composer, &mut commands);
                });
            });
            output.textures_delta.clear();
            entry = output.shapes.iter().find_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) if text.galley.text().contains("Contact…") => {
                    Some(text.visual_bounding_rect().intersect(clipped.clip_rect))
                }
                _ => None,
            });
        }
        entry
    }

    #[test]
    fn a_tap_on_attach_shows_the_contact_entry_on_screen() {
        let entry = contact_entry_after_tap().expect("the attach menu did not open");
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, PHONE);
        assert!(
            entry.is_positive() && screen.contains_rect(entry),
            "Contact… drawn at {entry:?}, outside the {PHONE:?} screen"
        );
    }

    /// Height of the composer after a few frames for the given draft.
    fn composer_height(draft: &str) -> f32 {
        let ctx = egui::Context::default();
        crate::ui::theme::apply(&ctx);
        let dialogs = FileDialogs::default();
        let mut draft = draft.to_owned();
        let mut editing = None;
        let mut replying = None;
        let mut height = 0.0;
        for _ in 0..3 {
            let screen_rect = Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(900.0, 600.0),
            ));
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect,
                    ..Default::default()
                },
                |ui| {
                    let mut commands = Vec::new();
                    egui::Panel::bottom("composer").show(ui, |ui| {
                        let composer = Composer {
                            conversation: ConversationId::Direct([1; 32]),
                            draft: &mut draft,
                            dialogs: &dialogs,
                            grab_focus: false,
                            editing: &mut editing,
                            replying: &mut replying,
                            last_own_text: None,
                            voice: None,
                            call_active: false,
                            can_share_contact: false,
                        };
                        show(ui, composer, &mut commands);
                        height = ui.min_rect().height();
                    });
                },
            );
            output.textures_delta.clear();
        }
        height
    }

    #[test]
    fn single_line_by_default_and_grows_with_lines() {
        let single = composer_height("");
        let multi = composer_height("one\ntwo\nthree");
        println!(
            "single={single} multi={multi} six={}",
            composer_height("1\n2\n3\n4\n5\n6")
        );
        assert!(
            single < 70.0,
            "empty composer should be one line, was {single}"
        );
        assert!(
            multi > single + 5.0,
            "composer should grow: {single} -> {multi}"
        );
    }
}
