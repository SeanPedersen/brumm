//! The composer while a voice message is recorded: the mic button (held down, pulsing with the
//! voice level) and, in place of the text pill, a blinking red dot, the time and a
//! "slide to cancel" label that follows the pointer and fades towards the cancel point.

use brumm_core::api::ConversationId;
use egui::{Align2, Color32, FontId, Rect, Sense, Vec2, pos2};

use super::VoiceUi;
use crate::ui::{icons, theme};

/// Sliding this far left of the press cancels the recording.
pub(super) const CANCEL_SLIDE: f32 = 120.0;
const BUTTON_SIZE: f32 = 40.0;
const ICON_SIZE: f32 = 22.0;
/// The ring around the held button grows this much at full voice.
const PULSE_MAX: f32 = 7.0;
const PULSE_ALPHA: u8 = 70;
/// Voice levels mapped onto the pulse, in dBFS.
const LEVEL_FLOOR_DB: f32 = -50.0;
const LEVEL_TOP_DB: f32 = -12.0;
const STRIP_HEIGHT: f32 = 44.0;
const DOT_RADIUS: f32 = 5.0;
const DOT_INSET: f32 = 14.0;
const TIMER_INSET: f32 = 30.0;
const TIMER_FONT_SIZE: f32 = 15.0;
const LABEL_FONT_SIZE: f32 = 14.0;
/// The dot fades in and out once per this many seconds.
const BLINK_PERIOD_S: f64 = 1.0;
/// The label moves at this share of the pointer's slide.
const LABEL_FOLLOW: f32 = 0.6;
const CANCEL_LABEL: &str = "‹  Slide left to cancel";
const SENDING_LABEL: &str = "Sending…";
const TENTHS_PER_SECOND: u128 = 10;
const MS_PER_TENTH: u128 = 100;

impl VoiceUi {
    /// The microphone in place of the send button: pressing it starts a recording.
    pub fn mic_button(
        &mut self,
        ui: &mut egui::Ui,
        conversation: ConversationId,
        call_active: bool,
    ) {
        let (rect, response) =
            ui.allocate_exact_size(Vec2::splat(BUTTON_SIZE), Sense::click_and_drag());
        if response.is_pointer_button_down_on()
            && let Some(pos) = response.interact_pointer_pos()
        {
            self.start_recording(conversation, pos.x, call_active);
        }
        let painter = ui.painter();
        let center = rect.center();
        let icon_rect = Rect::from_center_size(center, Vec2::splat(ICON_SIZE));
        let Some(recording) = self
            .recording
            .as_ref()
            .filter(|recording| recording.conversation == conversation)
        else {
            let color = if response.hovered() {
                theme::ACCENT_LIGHT
            } else {
                theme::MUTED_TEXT
            };
            icons::mic(painter, icon_rect, color);
            response.on_hover_text("Hold to record a voice message");
            return;
        };
        let pulse = level_fraction(recording.recorder.level()) * PULSE_MAX;
        let ring = Color32::from_rgba_unmultiplied(
            theme::ACCENT.r(),
            theme::ACCENT.g(),
            theme::ACCENT.b(),
            PULSE_ALPHA,
        );
        painter.circle_filled(center, BUTTON_SIZE / 2.0 + pulse, ring);
        painter.circle_filled(center, BUTTON_SIZE / 2.0, theme::ACCENT);
        icons::mic(painter, icon_rect, Color32::WHITE);
    }

    /// Fills the composer row left of the mic button while recording.
    pub fn recording_strip(&self, ui: &mut egui::Ui) {
        let Some(recording) = self.recording.as_ref() else {
            return;
        };
        let (rect, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), STRIP_HEIGHT),
            Sense::hover(),
        );
        let painter = ui.painter();
        let time = ui.input(|input| input.time);
        let blink = (0.5 + 0.5 * (time * std::f64::consts::TAU / BLINK_PERIOD_S).cos()) as f32;
        painter.circle_filled(
            pos2(rect.left() + DOT_INSET, rect.center().y),
            DOT_RADIUS,
            theme::DANGER.gamma_multiply(0.35 + 0.65 * blink),
        );
        painter.text(
            pos2(rect.left() + TIMER_INSET, rect.center().y),
            Align2::LEFT_CENTER,
            timer_text(recording.recorder.elapsed().as_millis()),
            FontId::proportional(TIMER_FONT_SIZE),
            theme::TEXT,
        );
        let (label, offset, fade) = if recording.sending {
            (SENDING_LABEL, 0.0, 1.0)
        } else {
            let slide = recording.slide.min(0.0);
            (
                CANCEL_LABEL,
                slide * LABEL_FOLLOW,
                1.0 + slide / CANCEL_SLIDE,
            )
        };
        painter.text(
            pos2(rect.center().x + offset, rect.center().y),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(LABEL_FONT_SIZE),
            theme::MUTED_TEXT.gamma_multiply(fade.clamp(0.0, 1.0)),
        );
    }
}

/// `m:ss,t` with tenths, like Telegram's recording timer.
fn timer_text(elapsed_ms: u128) -> String {
    let tenths = elapsed_ms / MS_PER_TENTH;
    let seconds = (tenths / TENTHS_PER_SECOND) as u64;
    format!(
        "{},{}",
        super::format_duration(seconds * 1_000),
        tenths % TENTHS_PER_SECOND
    )
}

/// RMS level (linear) as `0..=1` between the floor and the top of the pulse scale.
fn level_fraction(level: f32) -> f32 {
    let db = 20.0 * level.max(f32::MIN_POSITIVE).log10();
    ((db - LEVEL_FLOOR_DB) / (LEVEL_TOP_DB - LEVEL_FLOOR_DB)).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_timer_shows_tenths() {
        assert_eq!(timer_text(0), "0:00,0");
        assert_eq!(timer_text(3_450), "0:03,4");
        assert_eq!(timer_text(61_999), "1:01,9");
    }

    #[test]
    fn levels_map_onto_the_pulse() {
        assert_eq!(level_fraction(0.0), 0.0);
        assert_eq!(level_fraction(1.0), 1.0);
        let middle = level_fraction(10f32.powf(-31.0 / 20.0));
        assert!((middle - 0.5).abs() < 0.01, "{middle}");
    }
}
