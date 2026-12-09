//! Voice messages on desktop: [`VoiceRecorder`] records the microphone into an Ogg Opus file
//! (`brumm_core::voice` describes the format), [`VoicePlayer`] plays one back, optionally
//! faster with the pitch kept ([`crate::dsp::stretch`]). Both run on their own threads and
//! share the call's devices, mic chain and volume through [`crate::Controls`].

mod play;
mod record;

pub use play::VoicePlayer;
pub use record::{Recorded, VoiceRecorder};
