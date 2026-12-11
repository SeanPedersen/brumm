//! Voice messages, Telegram style (desktop only; the browser shows them as `.ogg` file cards).
//!
//! **Recording:** with an empty composer the send button is a microphone. Hold it to record,
//! release to send; slide left (or press Esc) to cancel. A press shorter than [`MIN_HOLD`]
//! only shows a hint. While recording, the composer shows a blinking dot, the time and a
//! slide-to-cancel label, and the button pulses with the voice level (`record.rs`).
//!
//! **Playing:** a voice bubble has a play/pause button, a waveform that fills as it plays (a
//! click on it seeks) and the duration, or the position while playing, plus a speed chip
//! (1×, 1.5×, 2×, pitch kept). When a message ends, the next message plays if it is a voice
//! message too. Playback stops when another chat opens.
//!
//! The bytes come from the database like a photo preview (`Command::LoadAttachment`); the
//! waveform and duration are read from the file once ([`brumm_core::voice::probe`]) and kept
//! in a small cache.

pub mod bubble;
#[cfg(not(target_family = "wasm"))]
mod record;

use std::sync::Arc;

use brumm_core::voice::VoiceInfo;

#[cfg(not(target_family = "wasm"))]
pub use native::VoiceUi;

/// A press shorter than this is a tap: it shows how to record instead.
#[cfg(not(target_family = "wasm"))]
const MIN_HOLD: web_time::Duration = web_time::Duration::from_millis(400);
const MS_PER_SECOND: u64 = 1_000;
const SECONDS_PER_MINUTE: u64 = 60;

/// What a voice bubble shows.
#[derive(Clone)]
pub struct VoiceView {
    /// `None` until the bytes were read.
    pub info: Option<Arc<VoiceInfo>>,
    pub play: PlayState,
    pub speed_label: &'static str,
}

/// The browser never plays, so it never builds the playing states.
#[cfg_attr(target_family = "wasm", allow(dead_code))]
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum PlayState {
    Idle,
    /// This message is the current one; `progress` is `0..=1`.
    Playing {
        progress: f32,
        position_ms: u64,
    },
    Paused {
        progress: f32,
        position_ms: u64,
    },
}

/// What the user did on a voice bubble.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum VoiceAction {
    PlayPause,
    /// Play from this fraction of the message.
    Seek(f32),
    CycleSpeed,
}

/// `m:ss`, as bubbles show durations.
pub fn format_duration(ms: u64) -> String {
    let seconds = ms / MS_PER_SECOND;
    format!(
        "{}:{:02}",
        seconds / SECONDS_PER_MINUTE,
        seconds % SECONDS_PER_MINUTE
    )
}

/// The browser has no audio stack yet: voice messages stay file cards there.
#[cfg(target_family = "wasm")]
#[derive(Default)]
pub struct VoiceUi;

#[cfg(target_family = "wasm")]
impl VoiceUi {
    pub const SUPPORTED: bool = false;

    pub fn tick(
        &mut self,
        _ctx: &egui::Context,
        _state: &crate::state::AppState,
        _commands: &mut Vec<brumm_core::api::Command>,
    ) {
    }

    pub fn note_open_chat(&mut self, _conversation: brumm_core::api::ConversationId) {}

    pub fn is_recording(&self, _conversation: brumm_core::api::ConversationId) -> bool {
        false
    }

    pub fn notice(&self) -> Option<&str> {
        None
    }

    pub fn mic_button(
        &mut self,
        _ui: &mut egui::Ui,
        _conversation: brumm_core::api::ConversationId,
        _call_active: bool,
    ) {
    }

    pub fn recording_strip(&self, _ui: &mut egui::Ui) {}

    pub fn wants_bytes(
        &self,
        _conversation: brumm_core::api::ConversationId,
        _message: &brumm_core::api::MessageView,
    ) -> bool {
        false
    }

    pub fn view(
        &mut self,
        _conversation: brumm_core::api::ConversationId,
        _message: &brumm_core::api::MessageView,
        _bytes: Option<&[u8]>,
    ) -> Option<VoiceView> {
        None
    }

    pub fn act(
        &mut self,
        _conversation: brumm_core::api::ConversationId,
        _message: &brumm_core::api::MessageView,
        _action: VoiceAction,
        _bytes: Option<Arc<[u8]>>,
        _commands: &mut Vec<brumm_core::api::Command>,
    ) {
    }

    pub fn reset(&mut self) {}
}

#[cfg(not(target_family = "wasm"))]
mod native {
    use std::{
        collections::{HashMap, VecDeque},
        sync::Arc,
    };

    use brumm_audio::{
        Controls,
        voice::{VoicePlayer, VoiceRecorder},
    };
    use brumm_core::{
        api::{Command, ConversationId, MessageView},
        voice::{self, Packets, VoiceInfo},
        wire::MessageId,
    };
    use web_time::{Duration, Instant};

    use super::{MIN_HOLD, PlayState, VoiceAction, VoiceView};
    use crate::{state::AppState, ui::time_fmt};

    /// Repaint rate while something records or plays (timer, waveform progress).
    const ANIMATION_INTERVAL: Duration = Duration::from_millis(33);
    const NOTICE_SHOWN: Duration = Duration::from_secs(3);
    const PROBE_CACHE_ENTRIES: usize = 256;
    /// Recordings shorter than this are dropped (a slip of the finger, not a message).
    const MIN_RECORDING: Duration = Duration::from_millis(500);
    const HOLD_HINT: &str = "Hold to record, release to send";
    /// Playback speeds the chip cycles through.
    const SPEEDS: [(f32, &str); 3] = [(1.0, "1×"), (1.5, "1.5×"), (2.0, "2×")];

    type Key = (ConversationId, MessageId);

    pub struct VoiceUi {
        controls: Controls,
        pub(super) recording: Option<Recording>,
        playback: Option<Playback>,
        probes: ProbeCache,
        speed: usize,
        notice: Option<(String, Instant)>,
        /// The press that started or ended a recording is still down: it must not start another.
        press_latched: bool,
        /// The chat shown in the last frame; playback stops when it changes.
        shown_chat: Option<ConversationId>,
    }

    pub(super) struct Recording {
        pub(super) conversation: ConversationId,
        pub(super) recorder: VoiceRecorder,
        pressed_at: Instant,
        origin_x: f32,
        /// Horizontal pointer movement since the press (negative = left).
        pub(super) slide: f32,
        /// Released: waiting for the recorder to hand over the file.
        pub(super) sending: bool,
    }

    struct Playback {
        key: Key,
        /// `None` while the bytes are being loaded.
        clip: Option<Arc<Packets>>,
        /// `None` while paused (or loading).
        player: Option<VoicePlayer>,
        /// Where a paused message resumes, or where a loading one starts.
        progress: f32,
        duration_ms: u64,
    }

    impl Playback {
        fn state(&self) -> PlayState {
            let (progress, position_ms) = match &self.player {
                Some(player) => (player.progress(), player.position().as_millis() as u64),
                None => (
                    self.progress,
                    (f64::from(self.progress) * self.duration_ms as f64) as u64,
                ),
            };
            if self.player.is_some() || self.clip.is_none() {
                PlayState::Playing {
                    progress,
                    position_ms,
                }
            } else {
                PlayState::Paused {
                    progress,
                    position_ms,
                }
            }
        }
    }

    /// Read waveforms and durations; `None` marks a file that is not a playable voice message.
    #[derive(Default)]
    struct ProbeCache {
        entries: HashMap<Key, Option<Arc<VoiceInfo>>>,
        order: VecDeque<Key>,
    }

    impl ProbeCache {
        fn get(&self, key: &Key) -> Option<&Option<Arc<VoiceInfo>>> {
            self.entries.get(key)
        }

        fn insert(&mut self, key: Key, probe: Option<Arc<VoiceInfo>>) {
            if self.entries.insert(key, probe).is_none() {
                self.order.push_back(key);
            }
            while self.entries.len() > PROBE_CACHE_ENTRIES {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.entries.remove(&oldest);
            }
        }
    }

    impl VoiceUi {
        pub const SUPPORTED: bool = true;

        /// `controls` is shared with calls and the sound settings; nothing opens yet.
        pub fn new(controls: Controls) -> Self {
            Self {
                controls,
                recording: None,
                playback: None,
                probes: ProbeCache::default(),
                speed: 0,
                notice: None,
                press_latched: false,
                shown_chat: None,
            }
        }

        /// With settings that are never saved; nothing opens a device until used.
        #[cfg(test)]
        pub fn for_tests() -> Self {
            Self::new(Controls::in_memory(brumm_audio::SoundSettings::default()))
        }

        /// Stops everything (log out).
        pub fn reset(&mut self) {
            *self = Self::new(self.controls.clone());
        }

        /// Once per frame, before the screens: gestures, finished recordings, playback ends.
        pub fn tick(&mut self, ctx: &egui::Context, state: &AppState, commands: &mut Vec<Command>) {
            let shown = self.shown_chat.take();
            if self
                .playback
                .as_ref()
                .is_some_and(|playback| Some(playback.key.0) != shown)
            {
                self.playback = None;
            }
            let (pointer_down, pointer_x, escape) = ctx.input(|input| {
                (
                    input.pointer.primary_down(),
                    input.pointer.interact_pos().map(|pos| pos.x),
                    input.key_pressed(egui::Key::Escape),
                )
            });
            if !pointer_down {
                self.press_latched = false;
            }
            self.track_hold(pointer_down, pointer_x, escape);
            self.collect_recording(commands);
            self.advance_playback(state, commands);
            if let Some((_, since)) = &self.notice
                && since.elapsed() > NOTICE_SHOWN
            {
                self.notice = None;
            }
            if self.recording.is_some() || self.playback.is_some() || self.notice.is_some() {
                ctx.request_repaint_after(ANIMATION_INTERVAL);
            }
        }

        /// The chat view calls this every frame it shows `conversation`.
        pub fn note_open_chat(&mut self, conversation: ConversationId) {
            self.shown_chat = Some(conversation);
        }

        pub fn is_recording(&self, conversation: ConversationId) -> bool {
            self.recording
                .as_ref()
                .is_some_and(|recording| recording.conversation == conversation)
        }

        /// A hint or error for the composer, while it is fresh.
        pub fn notice(&self) -> Option<&str> {
            self.notice.as_ref().map(|(text, _)| text.as_str())
        }

        fn show_notice(&mut self, text: impl Into<String>) {
            self.notice = Some((text.into(), Instant::now()));
        }

        /// The mic button was pressed at `x`.
        pub(super) fn start_recording(
            &mut self,
            conversation: ConversationId,
            x: f32,
            call_active: bool,
        ) {
            if self.press_latched || self.recording.is_some() {
                return;
            }
            self.press_latched = true;
            if call_active {
                self.show_notice("Voice messages cannot be recorded during a call");
                return;
            }
            self.playback = None;
            self.notice = None;
            self.recording = Some(Recording {
                conversation,
                recorder: VoiceRecorder::start(&self.controls),
                pressed_at: Instant::now(),
                origin_x: x,
                slide: 0.0,
                sending: false,
            });
        }

        fn track_hold(&mut self, pointer_down: bool, pointer_x: Option<f32>, escape: bool) {
            let Some(recording) = self
                .recording
                .as_mut()
                .filter(|recording| !recording.sending)
            else {
                return;
            };
            if escape {
                self.recording = None;
                return;
            }
            if recording.recorder.is_full() {
                recording.recorder.finish();
                recording.sending = true;
                return;
            }
            if pointer_down {
                if let Some(x) = pointer_x {
                    recording.slide = x - recording.origin_x;
                }
                if recording.slide < -super::record::CANCEL_SLIDE {
                    self.recording = None;
                }
                return;
            }
            if recording.pressed_at.elapsed() < MIN_HOLD {
                self.recording = None;
                self.show_notice(HOLD_HINT);
                return;
            }
            recording.recorder.finish();
            recording.sending = true;
        }

        fn collect_recording(&mut self, commands: &mut Vec<Command>) {
            let Some(recording) = self.recording.as_mut() else {
                return;
            };
            let Some(result) = recording.recorder.poll() else {
                return;
            };
            let conversation = recording.conversation;
            self.recording = None;
            match result {
                Ok(recorded) if recorded.duration >= MIN_RECORDING => {
                    commands.push(Command::SendFile {
                        conversation,
                        name: voice::file_name(&time_fmt::file_stamp_now()),
                        data: recorded.file,
                        id: None,
                    });
                }
                Ok(_) => self.show_notice(HOLD_HINT),
                Err(err) => {
                    tracing::warn!(?err, "voice recording failed");
                    self.show_notice(format!("Could not record: {err:#}"));
                }
            }
        }

        fn advance_playback(&mut self, state: &AppState, commands: &mut Vec<Command>) {
            let Some(playback) = self.playback.as_mut() else {
                return;
            };
            if playback.clip.is_none() {
                // Waiting for the bytes.
                if let Some(loaded) = state.attachments.get(&playback.key) {
                    let (key, from) = (playback.key, playback.progress);
                    self.start(key, from, Some(loaded.bytes.clone()), commands);
                }
                return;
            }
            let Some(player) = playback.player.as_mut() else {
                return;
            };
            if let Some(error) = player.error() {
                let message = format!("Could not play: {error}");
                self.playback = None;
                self.show_notice(message);
                return;
            }
            if !player.is_finished() {
                return;
            }
            let finished = playback.key;
            self.playback = None;
            if let Some(next) = next_voice_message(state, finished) {
                let bytes = state
                    .attachments
                    .get(&next)
                    .map(|loaded| loaded.bytes.clone());
                self.start(next, 0.0, bytes, commands);
            }
        }

        /// Whether the chat should load this message's bytes (to read its waveform).
        pub fn wants_bytes(&self, conversation: ConversationId, message: &MessageView) -> bool {
            is_voice(message) && self.probes.get(&(conversation, message.id)).is_none()
        }

        /// The bubble of a voice message, or `None` to show it as a file card.
        pub fn view(
            &mut self,
            conversation: ConversationId,
            message: &MessageView,
            bytes: Option<&[u8]>,
        ) -> Option<VoiceView> {
            if !is_voice(message) {
                return None;
            }
            let key = (conversation, message.id);
            let info = match (self.probes.get(&key), bytes) {
                (Some(probe), _) => Some(probe.clone()?),
                (None, Some(bytes)) => {
                    let probe = voice::probe(bytes).map(Arc::new);
                    self.probes.insert(key, probe.clone());
                    Some(probe?)
                }
                (None, None) => None,
            };
            let play = self
                .playback
                .as_ref()
                .filter(|playback| playback.key == key)
                .map_or(PlayState::Idle, Playback::state);
            Some(VoiceView {
                info,
                play,
                speed_label: SPEEDS[self.speed].1,
            })
        }

        pub fn act(
            &mut self,
            conversation: ConversationId,
            message: &MessageView,
            action: VoiceAction,
            bytes: Option<Arc<[u8]>>,
            commands: &mut Vec<Command>,
        ) {
            let key = (conversation, message.id);
            let current = self
                .playback
                .as_mut()
                .filter(|playback| playback.key == key);
            match (action, current) {
                (VoiceAction::CycleSpeed, _) => {
                    self.speed = (self.speed + 1) % SPEEDS.len();
                    if let Some(player) = self.playback.as_ref().and_then(|p| p.player.as_ref()) {
                        player.set_speed(SPEEDS[self.speed].0);
                    }
                }
                (VoiceAction::PlayPause, Some(playback)) => match playback.player.take() {
                    Some(player) => playback.progress = player.progress(),
                    None if playback.clip.is_none() => self.playback = None,
                    None => {
                        let from = playback.progress;
                        self.start(key, from, bytes, commands);
                    }
                },
                (VoiceAction::PlayPause, None) => self.start(key, 0.0, bytes, commands),
                (VoiceAction::Seek(fraction), Some(playback)) => match &playback.player {
                    Some(player) => player.seek(fraction),
                    None => playback.progress = fraction,
                },
                (VoiceAction::Seek(fraction), None) => self.start(key, fraction, bytes, commands),
            }
        }

        /// Plays `key` from `from`; without bytes, loads them and starts when they arrive.
        fn start(
            &mut self,
            key: Key,
            from: f32,
            bytes: Option<Arc<[u8]>>,
            commands: &mut Vec<Command>,
        ) {
            self.playback = None;
            let Some(bytes) = bytes else {
                commands.push(Command::LoadAttachment {
                    conversation: key.0,
                    id: key.1,
                    max_edge: 0,
                });
                self.playback = Some(Playback {
                    key,
                    clip: None,
                    player: None,
                    progress: from,
                    duration_ms: 0,
                });
                return;
            };
            let Some(clip) = voice::read_packets(&bytes).map(Arc::new) else {
                self.show_notice("This voice message cannot be played");
                return;
            };
            let duration_ms = clip.samples() * 1_000 / u64::from(voice::SAMPLE_RATE);
            let from = if from >= 1.0 { 0.0 } else { from };
            match VoicePlayer::start(&self.controls, clip.clone(), from, SPEEDS[self.speed].0) {
                Ok(player) => {
                    self.playback = Some(Playback {
                        key,
                        clip: Some(clip),
                        player: Some(player),
                        progress: from,
                        duration_ms,
                    });
                }
                Err(err) => self.show_notice(format!("Could not play: {err:#}")),
            }
        }
    }

    fn is_voice(message: &MessageView) -> bool {
        message
            .attachment
            .as_ref()
            .is_some_and(|attachment| voice::is_voice_name(&attachment.name))
    }

    /// The message right after `key`, if it is a voice message (Telegram plays those on).
    fn next_voice_message(state: &AppState, key: Key) -> Option<Key> {
        let messages = state.conversations.get(&key.0)?;
        let index = messages.iter().position(|message| message.id == key.1)?;
        let next = messages.get(index + 1)?;
        is_voice(next).then_some((key.0, next.id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations_read_as_minutes_and_seconds() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(9_999), "0:09");
        assert_eq!(format_duration(65_000), "1:05");
        assert_eq!(format_duration(600_000), "10:00");
    }
}
