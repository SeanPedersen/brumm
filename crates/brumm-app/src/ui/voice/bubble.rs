//! A voice message inside its bubble: a round play/pause button, the waveform (played part
//! highlighted; a click seeks), and below it the duration, or the position while it plays,
//! with a speed chip for the message that is playing. The waveform is longer for longer
//! messages, between [`MIN_WAVE_WIDTH`] and [`MAX_WAVE_WIDTH`].

use std::sync::Arc;

use egui::{Color32, FontId, Galley, Pos2, Rect, Vec2, pos2, vec2};

use super::{PlayState, VoiceAction, VoiceView, format_duration};
use crate::ui::{icons, theme};

const BUTTON_SIZE: f32 = 44.0;
const BUTTON_ICON_SIZE: f32 = 22.0;
const GAP: f32 = 10.0;
const MIN_WAVE_WIDTH: f32 = 110.0;
const MAX_WAVE_WIDTH: f32 = 210.0;
/// Extra waveform width per second of audio, up to the maximum.
const WAVE_WIDTH_PER_SECOND: f32 = 4.0;
const WAVE_HEIGHT: f32 = 22.0;
const WAVE_TOP: f32 = 3.0;
const BAR_WIDTH: f32 = 3.0;
const BAR_STEP: f32 = 5.0;
const BAR_MIN_HEIGHT: f32 = 2.0;
const CAPTION_FONT_SIZE: f32 = 12.0;
const CAPTION_BOTTOM: f32 = 2.0;
const CHIP_PADDING: Vec2 = vec2(5.0, 1.0);
const CHIP_GAP: f32 = 6.0;
const CHIP_RADIUS: f32 = 7.0;
const UNPLAYED_ALPHA: f32 = 0.45;
const MS_PER_SECOND: f32 = 1_000.0;

/// The measured parts of a voice bubble.
pub struct Layout {
    view: VoiceView,
    outgoing: bool,
    wave_width: f32,
    caption: Arc<Galley>,
    speed: Option<Arc<Galley>>,
}

/// Where the parts were painted, for clicks.
#[derive(Clone, Copy)]
pub struct Hit {
    button: Rect,
    wave: Rect,
    speed: Option<Rect>,
}

impl Hit {
    pub fn action_at(&self, pos: Pos2) -> Option<VoiceAction> {
        if self.button.contains(pos) {
            return Some(VoiceAction::PlayPause);
        }
        if self.speed.is_some_and(|speed| speed.contains(pos)) {
            return Some(VoiceAction::CycleSpeed);
        }
        if self.wave.expand2(vec2(0.0, WAVE_TOP)).contains(pos) {
            let fraction = (pos.x - self.wave.left()) / self.wave.width();
            return Some(VoiceAction::Seek(fraction.clamp(0.0, 1.0)));
        }
        None
    }
}

struct Palette {
    button: Color32,
    icon: Color32,
    played: Color32,
    unplayed: Color32,
    caption: Color32,
}

fn palette(outgoing: bool) -> Palette {
    if outgoing {
        Palette {
            button: theme::TEXT,
            icon: theme::OUTGOING_BUBBLE,
            played: theme::TEXT,
            unplayed: theme::OUTGOING_META.gamma_multiply(UNPLAYED_ALPHA),
            caption: theme::OUTGOING_META,
        }
    } else {
        Palette {
            button: theme::ACCENT,
            icon: Color32::WHITE,
            played: theme::ACCENT_LIGHT,
            unplayed: theme::MUTED_TEXT.gamma_multiply(UNPLAYED_ALPHA),
            caption: theme::MUTED_TEXT,
        }
    }
}

pub fn layout(ui: &egui::Ui, view: VoiceView, outgoing: bool, max_inner_width: f32) -> Layout {
    let duration_ms = view.info.as_ref().map_or(0, |info| info.duration_ms);
    let seconds = duration_ms as f32 / MS_PER_SECOND;
    let wave_width = (MIN_WAVE_WIDTH + seconds * WAVE_WIDTH_PER_SECOND)
        .min(MAX_WAVE_WIDTH)
        .min(max_inner_width - BUTTON_SIZE - GAP)
        .max(BAR_STEP);
    let colors = palette(outgoing);
    let caption_text = match view.play {
        PlayState::Idle => format_duration(duration_ms),
        PlayState::Playing { position_ms, .. } | PlayState::Paused { position_ms, .. } => {
            format_duration(position_ms)
        }
    };
    let caption = ui.painter().layout_no_wrap(
        caption_text,
        FontId::proportional(CAPTION_FONT_SIZE),
        colors.caption,
    );
    let speed = (view.play != PlayState::Idle).then(|| {
        ui.painter().layout_no_wrap(
            view.speed_label.to_owned(),
            FontId::proportional(CAPTION_FONT_SIZE),
            colors.caption,
        )
    });
    Layout {
        view,
        outgoing,
        wave_width,
        caption,
        speed,
    }
}

impl Layout {
    pub fn size(&self) -> Vec2 {
        vec2(BUTTON_SIZE + GAP + self.wave_width, BUTTON_SIZE)
    }

    /// Width of the caption row, where the time and ticks may follow.
    pub fn last_row_width(&self) -> f32 {
        let chip = self.speed.as_ref().map_or(0.0, |speed| {
            CHIP_GAP + speed.size().x + 2.0 * CHIP_PADDING.x
        });
        BUTTON_SIZE + GAP + self.caption.size().x + chip
    }

    pub fn paint(self, ui: &egui::Ui, origin: Pos2) -> Hit {
        let painter = ui.painter();
        let colors = palette(self.outgoing);
        let button = Rect::from_min_size(origin, Vec2::splat(BUTTON_SIZE));
        painter.circle_filled(button.center(), BUTTON_SIZE / 2.0, colors.button);
        let icon = Rect::from_center_size(button.center(), Vec2::splat(BUTTON_ICON_SIZE));
        match self.view.play {
            PlayState::Playing { .. } => icons::pause(painter, icon, colors.icon),
            PlayState::Idle | PlayState::Paused { .. } => icons::play(painter, icon, colors.icon),
        }

        let left = button.right() + GAP;
        let wave = Rect::from_min_size(
            pos2(left, origin.y + WAVE_TOP),
            vec2(self.wave_width, WAVE_HEIGHT),
        );
        let progress = match self.view.play {
            PlayState::Idle => 0.0,
            PlayState::Playing { progress, .. } | PlayState::Paused { progress, .. } => progress,
        };
        let bars = (self.wave_width / BAR_STEP).floor().max(1.0) as usize;
        let waveform = self
            .view
            .info
            .as_ref()
            .map(|info| info.waveform.as_slice())
            .unwrap_or_default();
        for (index, height) in bar_heights(waveform, bars).into_iter().enumerate() {
            let x = wave.left() + index as f32 * BAR_STEP;
            let bar_height = BAR_MIN_HEIGHT + height * (WAVE_HEIGHT - BAR_MIN_HEIGHT);
            let bar = Rect::from_min_max(
                pos2(x, wave.bottom() - bar_height),
                pos2(x + BAR_WIDTH, wave.bottom()),
            );
            let played = (index as f32 + 0.5) / bars as f32 <= progress;
            let color = if played {
                colors.played
            } else {
                colors.unplayed
            };
            painter.rect_filled(bar, BAR_WIDTH / 2.0, color);
        }

        let caption_top = button.bottom() - CAPTION_BOTTOM - self.caption.size().y;
        let caption_rect = Rect::from_min_size(pos2(left, caption_top), self.caption.size());
        painter.galley(caption_rect.min, self.caption, colors.caption);
        let speed = self.speed.map(|galley| {
            let chip = Rect::from_min_size(
                pos2(
                    caption_rect.right() + CHIP_GAP,
                    caption_rect.top() - CHIP_PADDING.y,
                ),
                galley.size() + 2.0 * CHIP_PADDING,
            );
            painter.rect_filled(chip, CHIP_RADIUS, colors.unplayed);
            painter.galley(chip.min + CHIP_PADDING, galley, colors.caption);
            chip
        });
        Hit {
            button,
            wave,
            speed,
        }
    }
}

/// `bars` heights in `0..=1` from the stored waveform (the loudest value of each stretch).
/// An unknown waveform is flat.
fn bar_heights(waveform: &[u8], bars: usize) -> Vec<f32> {
    if waveform.is_empty() {
        return vec![0.0; bars];
    }
    (0..bars)
        .map(|bar| {
            let start = bar * waveform.len() / bars;
            let end = ((bar + 1) * waveform.len() / bars)
                .max(start + 1)
                .min(waveform.len());
            let loudest = waveform[start.min(waveform.len() - 1)..end]
                .iter()
                .copied()
                .max()
                .unwrap_or(0);
            f32::from(loudest) / f32::from(u8::MAX)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_take_the_loudest_value_of_their_stretch() {
        let waveform: Vec<u8> = (0..100)
            .map(|index| if index == 42 { 255 } else { 0 })
            .collect();
        let bars = bar_heights(&waveform, 10);
        assert_eq!(bars.len(), 10);
        assert_eq!(bars[4], 1.0);
        assert_eq!(bars.iter().filter(|height| **height > 0.0).count(), 1);
        // More bars than values repeats them.
        assert_eq!(bar_heights(&[255, 0], 4), vec![1.0, 1.0, 0.0, 0.0]);
        assert_eq!(bar_heights(&[], 3), vec![0.0; 3]);
    }
}
