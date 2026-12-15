//! The local link between the desktop window and `brumm --background` (#19): postcard frames
//! over a socket in the profile dir (a named pipe on Windows). The window is a thin client:
//! it sends the same [`Command`]s and receives the same [`Event`]s it would exchange with an
//! in-process core, plus a few window-level messages.
//!
//! Every connection starts with [`handshake`]: both sides prove they know the profile's token,
//! so no other local user can read messages from the daemon or impersonate it.

pub mod handshake;
pub mod socket;
pub mod token;

use std::io;

use brumm_core::api::{Command, ConversationId, Event};
use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Larger than any event: a file is at most `MAX_FILE_BYTES` (10 MiB), sent whole in one event.
const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// Window → daemon.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ToDaemon {
    Command(Command),
    /// The window gained or lost the keyboard focus (no notifications while it has it).
    Focused(bool),
    /// "Keep running in the background" was switched.
    SetBackground(bool),
    /// The sound settings changed (their file text): a running call hears it at once.
    Sound(String),
    /// Stop brumm: drain the outbox and exit, whatever the background setting says.
    Quit,
    /// The sound window is open during a call: send the call microphone's meter (or stop).
    WatchMeter(bool),
}

/// Daemon → window.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub enum ToUi {
    /// Boxed: an `Event` is large, the other messages are tiny.
    Event(Box<Event>),
    /// Another process (an older brumm still draining) holds the profile; the core waits.
    ProfileInUse(bool),
    /// The current "keep running in the background" setting.
    Background(bool),
    /// Bring the window to the front (tray, notification, a second launch), on this chat.
    Show {
        conversation: Option<ConversationId>,
    },
    /// brumm is quitting: close the window.
    Quit,
    /// The call microphone's level, while the window watches it.
    Meter(Meter),
}

/// `brumm_audio::MeterReading` on the wire (the audio crate stays free of serde).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Meter {
    pub level_db: f32,
    pub floor_db: f32,
    pub speech: f32,
    pub frames: u64,
    pub clipped_frames: u64,
    pub gate_open: bool,
    pub high_floor: bool,
}

impl From<brumm_audio::MeterReading> for Meter {
    fn from(reading: brumm_audio::MeterReading) -> Self {
        Self {
            level_db: reading.level_db,
            floor_db: reading.floor_db,
            speech: reading.speech,
            frames: reading.frames,
            clipped_frames: reading.clipped_frames,
            gate_open: reading.gate_open,
            high_floor: reading.high_floor,
        }
    }
}

impl From<Meter> for brumm_audio::MeterReading {
    fn from(meter: Meter) -> Self {
        Self {
            level_db: meter.level_db,
            floor_db: meter.floor_db,
            speech: meter.speech,
            frames: meter.frames,
            clipped_frames: meter.clipped_frames,
            gate_open: meter.gate_open,
            high_floor: meter.high_floor,
        }
    }
}

/// Writes one length-prefixed postcard frame.
pub async fn write_frame<T: Serialize>(
    writer: &mut (impl AsyncWrite + Unpin),
    message: &T,
) -> io::Result<()> {
    let bytes = postcard::to_stdvec(message).map_err(io::Error::other)?;
    let length = u32::try_from(bytes.len())
        .ok()
        .filter(|length| *length as usize <= MAX_FRAME_BYTES)
        .ok_or_else(|| io::Error::other("frame too large"))?;
    writer.write_all(&length.to_le_bytes()).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await
}

/// Reads one frame; `UnexpectedEof` once the other side closed the connection.
pub async fn read_frame<T: DeserializeOwned>(
    reader: &mut (impl AsyncRead + Unpin),
) -> io::Result<T> {
    let length = reader.read_u32_le().await? as usize;
    if length > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).await?;
    postcard::from_bytes(&bytes).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_round_trip() {
        let (mut client, mut server) = tokio::io::duplex(1024);
        write_frame(&mut client, &ToDaemon::Focused(true))
            .await
            .unwrap();
        write_frame(&mut client, &ToDaemon::Sound("volume = 1".into()))
            .await
            .unwrap();
        assert!(matches!(
            read_frame::<ToDaemon>(&mut server).await.unwrap(),
            ToDaemon::Focused(true)
        ));
        assert!(matches!(
            read_frame::<ToDaemon>(&mut server).await.unwrap(),
            ToDaemon::Sound(text) if text == "volume = 1"
        ));
        drop(client);
        let closed = read_frame::<ToDaemon>(&mut server).await.unwrap_err();
        assert_eq!(closed.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn meter_survives_the_wire_unchanged() {
        let reading = brumm_audio::MeterReading {
            level_db: -23.5,
            floor_db: -61.0,
            speech: 0.75,
            frames: 1234,
            clipped_frames: 3,
            gate_open: true,
            high_floor: false,
        };
        let bytes = postcard::to_stdvec(&ToUi::Meter(reading.into())).unwrap();
        let ToUi::Meter(meter) = postcard::from_bytes(&bytes).unwrap() else {
            panic!("expected a meter");
        };
        assert_eq!(brumm_audio::MeterReading::from(meter), reading);
    }

    #[tokio::test]
    async fn rejects_an_oversized_length() {
        let (mut client, mut server) = tokio::io::duplex(64);
        let too_large = (MAX_FRAME_BYTES as u32 + 1).to_le_bytes();
        tokio::io::AsyncWriteExt::write_all(&mut client, &too_large)
            .await
            .unwrap();
        let err = read_frame::<ToUi>(&mut server).await.unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }
}
