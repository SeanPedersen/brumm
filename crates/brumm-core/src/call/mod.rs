//! Voice calls, the pure part (SPEC.md §16): the call state machine ([`session`]), the media
//! datagram format ([`frame`]), the jitter buffer between network and speaker ([`jitter`]) and
//! the boundary to the platform's audio ([`audio`]). No I/O here; the node glue lives in
//! `node/calls/`.
//!
//! Signalling travels as [`crate::wire::CallSignal`] inside Olm. Media runs on its own ALPN:
//! the answering device dials the caller, presents the call token on one bi-stream, then both
//! sides exchange Opus frames as QUIC datagrams.

pub mod audio;
pub mod frame;
pub mod jitter;
pub mod session;

use serde::{Deserialize, Serialize};

use crate::wire::{CallId, CallToken};

/// ALPN of the media connection, separate from the chat protocol.
pub const CALL_ALPN: &[u8] = b"brumm/call/1";
/// Audio frames are this long (Opus, 48 kHz, mono).
pub const FRAME_MS: u64 = 20;
/// Largest encoded frame accepted. Opus at voice bitrates needs a few hundred bytes at most.
pub const MAX_FRAME_BYTES: usize = 1000;

/// First (and only) message on the media connection's bi-stream, from the answering device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaHello {
    pub call: CallId,
    pub token: CallToken,
}

/// Largest encoded [`MediaHello`] a caller reads.
pub const MAX_HELLO_BYTES: usize = 128;
/// The caller's one-byte answer to [`MediaHello`].
pub const HELLO_ACCEPTED: u8 = 1;
/// QUIC application close code when a side hangs up.
pub const HANGUP_CODE: u32 = 0;
