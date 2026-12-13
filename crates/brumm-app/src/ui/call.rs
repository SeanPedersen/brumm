//! Voice calls in the UI (SPEC.md §16): the call bar across the top of the window (ringing,
//! connecting, running, ended), the phone button in a contact's chat header, the text of the
//! call lines in a chat, and the ring tones. Calls need native audio, so the browser build
//! shows call lines but offers no calls yet.

use brumm_core::api::{CallPhase, CallView, Command, ConversationId, Direction, MessageView};
use brumm_core::identity::UserKey;
use brumm_core::wire::CallOutcome;
use egui::{Color32, Painter, Rect, Sense, Vec2};
use web_time::{Duration, Instant};

use crate::{
    state::AppState,
    ui::{
        bubble::{CardIcon, CardText},
        icons,
        sound::SoundUi,
        theme,
    },
};

/// How long the bar shows how a call ended.
const ENDED_SHOWN: Duration = Duration::from_millis(2_500);
const ROUND_BUTTON_SIZE: f32 = 38.0;
const ROUND_ICON_SIZE: f32 = 20.0;
const ROUND_BUTTON_GAP: f32 = 10.0;
const HEADER_BUTTON_SIZE: f32 = 34.0;
const PHONE_ICON_SIZE: f32 = 18.0;
const ACCEPT_GREEN: Color32 = Color32::from_rgb(0x3C, 0xA5, 0x5C);
/// Brighter fill under the pointer.
const HOVER_GAIN: f32 = 1.2;
const MS_PER_SECOND: u64 = 1_000;
const CALL_BACK_HINT: &str = "tap to call back";
/// The line of a call card where there are no calls (browser).
const VOICE_CALL: &str = "Voice call";
const SECONDS_PER_MINUTE: u64 = 60;
const SECONDS_PER_HOUR: u64 = 3_600;

/// Calls need the desktop's audio stack (the browser follows in V2).
pub const SUPPORTED: bool = cfg!(not(target_family = "wasm"));

/// UI-side state of calls: when the shown call ended, and the tone playing.
#[derive(Default)]
pub struct CallUi {
    ended: Option<(brumm_core::api::CallId, Instant)>,
    #[cfg(not(target_family = "wasm"))]
    tone: Option<(brumm_audio::Tone, brumm_audio::AudioThread)>,
    /// The incoming call we already asked the window manager to flag.
    flagged: Option<brumm_core::api::CallId>,
}

/// The text of a call line in the chat list and in search ("Outgoing call · 2:31").
pub fn line_text(direction: Direction, outcome: CallOutcome) -> String {
    let title = title(direction, outcome);
    match outcome {
        CallOutcome::Completed { duration_ms } => format!("{title} · {}", duration(duration_ms)),
        _ => title.to_owned(),
    }
}

/// How a call went, from this side.
fn title(direction: Direction, outcome: CallOutcome) -> &'static str {
    let incoming = direction == Direction::Incoming;
    match outcome {
        CallOutcome::Completed { .. } if incoming => "Incoming call",
        CallOutcome::Completed { .. } => "Outgoing call",
        CallOutcome::Declined => "Declined call",
        _ if incoming => "Missed call",
        CallOutcome::Cancelled => "Cancelled call",
        CallOutcome::NoAnswer => "No answer",
        CallOutcome::Busy => "Busy",
        CallOutcome::Failed => "Call failed",
    }
}

/// A call line as a card in its chat: how it went, then its length and whether a tap calls back.
pub fn card(
    state: &AppState,
    conversation: &ConversationId,
    message: &MessageView,
) -> Option<CardText> {
    let outcome = message.call?;
    let length = match outcome {
        CallOutcome::Completed { duration_ms } => Some(duration(duration_ms)),
        _ => None,
    };
    let hint = callable(state, conversation).then_some(CALL_BACK_HINT);
    let line = match (length, hint) {
        (Some(length), Some(hint)) => format!("{length} · {hint}"),
        (Some(length), None) => length,
        (None, Some(hint)) => capitalized(hint),
        (None, None) => VOICE_CALL.to_owned(),
    };
    Some(CardText {
        title: title(message.direction, outcome).to_owned(),
        line,
        icon: CardIcon::Call,
    })
}

/// What a tap on a call card sends: a call to the same contact, if one can start now.
pub fn call_back(
    state: &AppState,
    conversation: &ConversationId,
    message: &MessageView,
) -> Option<Command> {
    message.call?;
    let ConversationId::Direct(contact) = *conversation else {
        return None;
    };
    (callable(state, conversation) && idle(state)).then_some(Command::StartCall { contact })
}

/// A 1:1 chat with a contact, on a platform that has calls.
fn callable(state: &AppState, conversation: &ConversationId) -> bool {
    SUPPORTED && matches!(conversation, ConversationId::Direct(_)) && !state.is_notes(conversation)
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// `m:ss`, or `h:mm:ss` from an hour on.
fn duration(ms: u64) -> String {
    let seconds = ms / MS_PER_SECOND;
    let (hours, minutes, seconds) = (
        seconds / SECONDS_PER_HOUR,
        seconds % SECONDS_PER_HOUR / SECONDS_PER_MINUTE,
        seconds % SECONDS_PER_MINUTE,
    );
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// What the bar says about the call.
fn status(call: &CallView, name: &str, now_ms: u64) -> String {
    match call.phase {
        CallPhase::Ringing if call.outgoing => format!("Calling {name}…"),
        CallPhase::Ringing => format!("{name} is calling"),
        CallPhase::Connecting => format!("Connecting to {name}…"),
        CallPhase::Active { since_ms } => {
            format!("{name} · {}", duration(now_ms.saturating_sub(since_ms)))
        }
        CallPhase::Ended(None) => "Answered on another device".to_owned(),
        CallPhase::Ended(Some(CallOutcome::Completed { duration_ms })) => {
            format!("Call ended · {}", duration(duration_ms))
        }
        CallPhase::Ended(Some(CallOutcome::Declined)) => "Call declined".to_owned(),
        CallPhase::Ended(Some(CallOutcome::Busy)) => format!("{name} is busy"),
        CallPhase::Ended(Some(CallOutcome::NoAnswer)) => "No answer".to_owned(),
        CallPhase::Ended(Some(CallOutcome::Failed)) => "Call failed".to_owned(),
        CallPhase::Ended(Some(CallOutcome::Cancelled)) => "Call ended".to_owned(),
    }
}

/// Whether a new call can start now (none is ringing or running).
pub fn idle(state: &AppState) -> bool {
    state
        .call
        .as_ref()
        .is_none_or(|call| matches!(call.phase, CallPhase::Ended(_)))
}

/// The bar across the top while a call rings, runs, or just ended. Also drives the tones.
pub fn show_bar(
    ui: &mut egui::Ui,
    state: &mut AppState,
    call_ui: &mut CallUi,
    sound: &mut SoundUi,
    commands: &mut Vec<Command>,
) {
    expire_ended(state, call_ui);
    update_tone(state, call_ui, sound);
    flag_incoming(ui.ctx(), state, call_ui);
    let Some(call) = state.call.clone() else {
        return;
    };
    let name = display_name(state, &call.peer);
    let now_ms = brumm_core::clock::now_ms();
    egui::Panel::top("call_bar")
        .frame(
            egui::Frame::new()
                .fill(theme::ROW_SELECTED)
                .inner_margin(egui::Margin::symmetric(16, 8)),
        )
        .show(ui, |ui| {
            ui.horizontal_centered(|ui| {
                ui.label(
                    egui::RichText::new(status(&call, &name, now_ms))
                        .size(15.0)
                        .strong(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    buttons(ui, &call, commands);
                    if SoundUi::SUPPORTED && settings_button(ui) {
                        sound.open();
                    }
                });
            });
        });
    match call.phase {
        // The running time ticks every second.
        CallPhase::Active { .. } => ui.ctx().request_repaint_after(Duration::from_secs(1)),
        CallPhase::Ended(_) => ui.ctx().request_repaint_after(ENDED_SHOWN),
        _ => {}
    }
}

/// Round icon buttons, laid out right to left.
fn buttons(ui: &mut egui::Ui, call: &CallView, commands: &mut Vec<Command>) {
    ui.spacing_mut().item_spacing.x = ROUND_BUTTON_GAP;
    let id = call.id;
    match call.phase {
        CallPhase::Ringing if !call.outgoing => {
            if round_button(ui, ACCEPT_GREEN, theme::TEXT, icons::phone, "Accept") {
                commands.push(Command::AcceptCall { call: id });
            }
            if round_button(ui, theme::DANGER, theme::TEXT, icons::phone_down, "Decline") {
                commands.push(Command::DeclineCall { call: id });
            }
        }
        CallPhase::Ended(_) => {}
        _ => {
            if round_button(ui, theme::DANGER, theme::TEXT, icons::phone_down, "Hang up") {
                commands.push(Command::HangUp { call: id });
            }
            if matches!(call.phase, CallPhase::Active { .. }) {
                // A toggle: inverted (light) while the microphone is off.
                let clicked = if call.muted {
                    round_button(ui, theme::TEXT, theme::SIDEBAR_BG, icons::mic_off, "Unmute")
                } else {
                    round_button(ui, theme::INPUT_BG, theme::TEXT, icons::mic, "Mute")
                };
                if clicked {
                    commands.push(Command::SetCallMuted {
                        call: id,
                        muted: !call.muted,
                    });
                }
            }
        }
    }
}

/// A filled circle with a line icon; `true` when clicked.
fn round_button(
    ui: &mut egui::Ui,
    fill: Color32,
    icon_color: Color32,
    icon: fn(&Painter, Rect, Color32),
    tip: &str,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(ROUND_BUTTON_SIZE), Sense::click());
    let fill = if response.hovered() {
        ui.set_cursor_icon(egui::CursorIcon::PointingHand);
        fill.gamma_multiply(HOVER_GAIN)
    } else {
        fill
    };
    ui.painter()
        .circle_filled(rect.center(), ROUND_BUTTON_SIZE / 2.0, fill);
    let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(ROUND_ICON_SIZE));
    icon(ui.painter(), icon_rect, icon_color);
    response.on_hover_text(tip).clicked()
}

/// Cog that opens the sound settings; `true` when clicked.
fn settings_button(ui: &mut egui::Ui) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(HEADER_BUTTON_SIZE), Sense::click());
    let hovered = response.hovered();
    if hovered {
        ui.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let color = if hovered {
        theme::TEXT
    } else {
        theme::MUTED_TEXT_ON_SELECTED
    };
    let icon = Rect::from_center_size(rect.center(), Vec2::splat(ROUND_ICON_SIZE));
    icons::cog(ui.painter(), icon, color);
    response.on_hover_text("Sound settings").clicked()
}

/// Phone button in a contact's chat header; `true` when clicked.
pub fn header_button(ui: &mut egui::Ui) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(HEADER_BUTTON_SIZE), Sense::click());
    let hovered = response.hovered();
    if hovered {
        ui.painter()
            .circle_filled(rect.center(), HEADER_BUTTON_SIZE / 2.0, theme::ROW_HOVER);
        ui.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let color = if hovered {
        theme::ACCENT_LIGHT
    } else {
        theme::MUTED_TEXT
    };
    let icon = egui::Rect::from_center_size(rect.center(), Vec2::splat(PHONE_ICON_SIZE));
    icons::phone(ui.painter(), icon, color);
    response.on_hover_text("Voice call").clicked()
}

fn display_name(state: &AppState, peer: &UserKey) -> String {
    state
        .contacts
        .iter()
        .find(|contact| contact.user_key == *peer)
        .map(|contact| contact.display_name.clone())
        .unwrap_or_else(|| "Contact".to_owned())
}

/// Drops an ended call from the bar after [`ENDED_SHOWN`].
fn expire_ended(state: &mut AppState, call_ui: &mut CallUi) {
    let Some(call) = &state.call else {
        call_ui.ended = None;
        return;
    };
    if !matches!(call.phase, CallPhase::Ended(_)) {
        call_ui.ended = None;
        return;
    }
    let (id, since) = *call_ui.ended.get_or_insert((call.id, Instant::now()));
    if id != call.id {
        call_ui.ended = Some((call.id, Instant::now()));
    } else if since.elapsed() >= ENDED_SHOWN {
        state.call = None;
        call_ui.ended = None;
    }
}

/// Asks the window manager to flag the window once per incoming call.
fn flag_incoming(ctx: &egui::Context, state: &AppState, call_ui: &mut CallUi) {
    let Some(call) = state
        .call
        .as_ref()
        .filter(|call| !call.outgoing && call.phase == CallPhase::Ringing)
    else {
        return;
    };
    if call_ui.flagged.replace(call.id) != Some(call.id) {
        ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
            egui::UserAttentionType::Critical,
        ));
    }
}

#[cfg(not(target_family = "wasm"))]
fn update_tone(state: &AppState, call_ui: &mut CallUi, sound: &SoundUi) {
    use brumm_audio::Tone;
    let wanted = state.call.as_ref().and_then(|call| match call.phase {
        CallPhase::Ringing if call.outgoing => Some(Tone::Ringback),
        CallPhase::Ringing => Some(Tone::Ring),
        _ => None,
    });
    if call_ui.tone.as_ref().map(|(tone, _)| *tone) == wanted {
        return;
    }
    call_ui.tone = None;
    let Some(tone) = wanted else { return };
    match brumm_audio::play_tone(tone, sound.controls()) {
        Ok(playing) => call_ui.tone = Some((tone, playing)),
        Err(err) => tracing::warn!(?err, "could not play the call tone"),
    }
}

#[cfg(target_family = "wasm")]
fn update_tone(_state: &AppState, _call_ui: &mut CallUi, _sound: &SoundUi) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn call_line(direction: Direction, outcome: CallOutcome) -> MessageView {
        MessageView {
            id: [1; 16],
            conversation: ConversationId::Direct([2; 32]),
            direction,
            text: String::new(),
            attachment: None,
            reactions: Default::default(),
            sent_at_ms: 0,
            status: brumm_core::api::DeliveryStatus::Delivered,
            edited: false,
            reply: None,
            sender: None,
            system: false,
            call: Some(outcome),
            retention: None,
            contact: None,
        }
    }

    #[test]
    fn a_call_line_is_a_card_that_calls_back() {
        let state = AppState::default();
        let chat = ConversationId::Direct([2; 32]);
        let done = call_line(
            Direction::Outgoing,
            CallOutcome::Completed {
                duration_ms: 65_400,
            },
        );
        let text = card(&state, &chat, &done).expect("a call card");
        assert_eq!(text.title, "Outgoing call");
        assert_eq!(text.icon, CardIcon::Call);
        assert!(text.line.starts_with("1:05"), "{}", text.line);
        let missed = call_line(Direction::Incoming, CallOutcome::NoAnswer);
        assert_eq!(card(&state, &chat, &missed).unwrap().title, "Missed call");
        if SUPPORTED {
            assert!(matches!(
                call_back(&state, &chat, &missed),
                Some(Command::StartCall { contact }) if contact == [2; 32]
            ));
        }
        let group = ConversationId::Group([3; 32]);
        assert!(call_back(&state, &group, &missed).is_none());
    }

    #[test]
    fn durations_read_like_a_clock() {
        assert_eq!(duration(0), "0:00");
        assert_eq!(duration(65_400), "1:05");
        assert_eq!(duration(3_723_000), "1:02:03");
    }

    #[test]
    fn missed_calls_read_the_same_for_every_reason() {
        for outcome in [
            CallOutcome::Cancelled,
            CallOutcome::NoAnswer,
            CallOutcome::Busy,
        ] {
            assert_eq!(line_text(Direction::Incoming, outcome), "Missed call");
        }
        assert_eq!(
            line_text(Direction::Outgoing, CallOutcome::NoAnswer),
            "No answer"
        );
        assert_eq!(
            line_text(
                Direction::Outgoing,
                CallOutcome::Completed {
                    duration_ms: 61_000
                }
            ),
            "Outgoing call · 1:01"
        );
    }
}
