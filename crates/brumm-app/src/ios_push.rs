//! APNs registration on iOS. The host app (`ios-egui/Host/Push.swift`) asks for notification
//! permission and holds the device token; this hands the token to the core once per launch and
//! again whenever it changes, but only once an identity exists (the registration is signed by it).
//!
//! Push is optional: without a token, or with an unreachable gateway, nothing else changes and
//! messages still arrive through the mailbox when the app opens.
//!
//! `unsafe` is the one call into the host; only the token's hex text crosses it.

#![allow(unsafe_code)]

use std::time::{Duration, Instant};

use brumm_core::api::Command;

/// APNs tokens are at most 100 bytes, i.e. 200 hex characters.
const TOKEN_CAPACITY: usize = 256;
/// The token arrives a moment after launch; frames in between only look this often.
const CHECK_INTERVAL: Duration = Duration::from_secs(2);

unsafe extern "C" {
    /// Writes at most `capacity` bytes of the hex device token and returns their count, 0 while
    /// there is none (permission not granted, or registration still pending).
    fn brumm_ios_push_token(token: *mut u8, capacity: usize) -> usize;
}

#[derive(Default)]
pub struct PushRegistration {
    registered: Option<String>,
    next_check: Option<Instant>,
}

impl PushRegistration {
    /// The registration to send now, if the token is new to this launch.
    pub fn poll(&mut self, has_identity: bool, now: Instant) -> Option<Command> {
        if !has_identity || self.next_check.is_some_and(|next| now < next) {
            return None;
        }
        self.next_check = Some(now + CHECK_INTERVAL);
        let token = device_token()?;
        if self.registered.as_ref() == Some(&token) {
            return None;
        }
        self.registered = Some(token.clone());
        Some(Command::RegisterPush { token: Some(token) })
    }
}

fn device_token() -> Option<String> {
    let mut token = vec![0u8; TOKEN_CAPACITY];
    // SAFETY: the pointer and length describe `token`; the host copies at most that many bytes.
    let length = unsafe { brumm_ios_push_token(token.as_mut_ptr(), token.len()) };
    token.truncate(length);
    String::from_utf8(token).ok().filter(|token| !token.is_empty())
}
