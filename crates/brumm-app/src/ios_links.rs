//! Links between the app and iOS (`ios-egui/Host/Links.swift`): the link the app was opened with
//! (a universal link or a `brumm://` link) and the system share sheet for our invite.
//!
//! `unsafe` is the two calls into the host; only link text crosses them.

#![allow(unsafe_code)]

/// Longer than any invite link; the host drops a longer one.
const LINK_CAPACITY: usize = 4096;

unsafe extern "C" {
    /// Writes at most `capacity` bytes of the last opened link and forgets it; returns their
    /// count, 0 if there is none.
    fn brumm_ios_take_opened_link(link: *mut u8, capacity: usize) -> usize;
    /// Shows the share sheet for `length` bytes of UTF-8 text at `text` (copied before return).
    fn brumm_ios_share(text: *const u8, length: usize);
}

pub fn take_opened() -> Option<String> {
    let mut link = vec![0u8; LINK_CAPACITY];
    // SAFETY: the pointer and length describe `link`; the host copies at most that many bytes.
    let length = unsafe { brumm_ios_take_opened_link(link.as_mut_ptr(), link.len()) };
    link.truncate(length);
    String::from_utf8(link).ok().filter(|link| !link.is_empty())
}

pub fn share(text: &str) {
    // SAFETY: the pointer and length describe `text`, which outlives the call.
    unsafe { brumm_ios_share(text.as_ptr(), text.len()) }
}
