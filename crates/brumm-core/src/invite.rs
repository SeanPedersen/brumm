//! Invite tickets: everything a peer needs to reach the inviting device, prove it was invited
//! and open an Olm session to it (via the device's fallback key). The full profile with all
//! devices is exchanged inside the encrypted Hello / HelloAck, which keeps invites QR-sized.
//!
//! An invite works for anyone holding it until it expires ([`INVITE_TTL_MS`]). It names the
//! device's mailbox, so it can be accepted while the inviter is offline (SPEC.md §5.1).
//!
//! Links come in two forms, both accepted: `brumm://invite/<payload>` and, when the build knows
//! the web client's address (`BRUMM_WEB_URL`), `<web url>/invite#<payload>`. The https form opens
//! the app as a universal link; the payload sits in the fragment, so it never reaches the server.

use iroh::EndpointAddr;
use serde::{Deserialize, Serialize};

use crate::{
    crypto::OneTimeKey,
    identity::{DeviceCert, UserKey, normalize_display_name},
    mailbox::{self, MailboxAddress},
    wire::{self, InviteSecret, UriError},
};

const INVITE_PREFIX: &str = "brumm://invite/";
/// Path and fragment mark of the https form, after the web client's address.
const WEB_INVITE_MARK: &str = "/invite#";
const INVITE_VERSION: u8 = 4;
pub const INVITE_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// How long either side remembers an invite: a Hello posted just before it expired may sit in
/// the mailbox for a letter's lifetime.
pub const INVITE_KEEP_MS: u64 = INVITE_TTL_MS + mailbox::LETTER_TTL.as_millis() as u64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invite {
    pub version: u8,
    pub display_name: String,
    pub device_cert: DeviceCert,
    pub device_addr: EndpointAddr,
    pub secret: InviteSecret,
    /// The inviting device's Olm fallback key: reusable, so every invitee can open a session.
    pub session_key: OneTimeKey,
    /// Where the inviting device receives letters, for a Hello while it is offline.
    pub mailbox: MailboxAddress,
}

#[derive(Debug, thiserror::Error)]
pub enum InviteError {
    #[error(transparent)]
    Uri(#[from] UriError),
    #[error("invite was created by a different brumm version")]
    UnsupportedVersion,
    #[error("invite signature is invalid")]
    InvalidCert,
}

impl Invite {
    pub fn new(
        display_name: String,
        device_cert: DeviceCert,
        device_addr: EndpointAddr,
        secret: InviteSecret,
        session_key: OneTimeKey,
        mailbox: MailboxAddress,
    ) -> Self {
        Self {
            version: INVITE_VERSION,
            display_name,
            device_cert,
            device_addr,
            secret,
            session_key,
            mailbox,
        }
    }

    pub fn user_key(&self) -> UserKey {
        self.device_cert.user_key
    }

    /// The https form if this build knows the web client, else the `brumm://` form.
    pub fn to_link(&self) -> String {
        let link = wire::to_uri(INVITE_PREFIX, self);
        match option_env!("BRUMM_WEB_URL") {
            Some(web) => web_link(web, &link),
            None => link,
        }
    }

    pub fn from_link(link: &str) -> Result<Self, InviteError> {
        let invite: Invite = wire::from_uri(INVITE_PREFIX, &app_link(link))?;
        if invite.version != INVITE_VERSION {
            return Err(InviteError::UnsupportedVersion);
        }
        let consistent = invite.device_cert.verify()
            && invite.device_cert.device_id == invite.device_addr.id
            && normalize_display_name(&invite.display_name).as_ref() == Some(&invite.display_name);
        if !consistent {
            return Err(InviteError::InvalidCert);
        }
        if !invite.mailbox.is_valid() {
            return Err(InviteError::Uri(UriError::Malformed));
        }
        Ok(invite)
    }
}

/// True for either form of an invite link (a cheap check, before parsing).
pub fn is_invite_link(text: &str) -> bool {
    app_link(text).starts_with(INVITE_PREFIX)
}

/// `brumm://invite/<payload>` as `<web>/invite#<payload>`.
fn web_link(web: &str, app_link: &str) -> String {
    let payload = app_link.strip_prefix(INVITE_PREFIX).unwrap_or(app_link);
    format!("{}{WEB_INVITE_MARK}{payload}", web.trim_end_matches('/'))
}

/// Any https invite link (whichever host served it) in the `brumm://` form; other text unchanged.
fn app_link(link: &str) -> String {
    let link = link.trim();
    let is_web = link.starts_with("https://") || link.starts_with("http://");
    match link.split_once(WEB_INVITE_MARK) {
        Some((_, payload)) if is_web => format!("{INVITE_PREFIX}{payload}"),
        _ => link.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::UserIdentity;

    fn invite() -> Invite {
        let identity = UserIdentity::generate();
        let device = iroh::SecretKey::generate().public();
        let cert = identity.certify_device(device, [3; 32], 1);
        Invite::new(
            "alice".into(),
            cert,
            EndpointAddr::from(device),
            [9; 16],
            [8; 32],
            mailbox::address(&[6; 32], mailbox::default_relays()),
        )
    }

    #[test]
    fn link_roundtrip() {
        let invite = invite();
        assert_eq!(Invite::from_link(&invite.to_link()).unwrap(), invite);
    }

    #[test]
    fn both_link_forms_parse() {
        let invite = invite();
        let app = wire::to_uri(INVITE_PREFIX, &invite);
        let web = web_link("https://chat.example.org/", &app);
        assert!(web.starts_with("https://chat.example.org/invite#"));
        for link in [app.as_str(), web.as_str()] {
            assert!(is_invite_link(link));
            assert_eq!(Invite::from_link(link).unwrap(), invite);
        }
        assert!(!is_invite_link("https://chat.example.org/"));
        assert!(!is_invite_link("ftp://x/invite#abc"));
    }

    /// The https link must stay small enough for a QR code a phone camera reads at a glance.
    #[test]
    fn link_stays_qr_sized() {
        const MAX_QR_LINK_CHARS: usize = 600;
        let link = web_link(
            "https://chat.example.org",
            &wire::to_uri(INVITE_PREFIX, &invite()),
        );
        assert!(link.len() <= MAX_QR_LINK_CHARS, "{} chars", link.len());
    }

    #[test]
    fn rejects_garbage() {
        assert!(matches!(
            Invite::from_link("hello"),
            Err(InviteError::Uri(UriError::WrongPrefix))
        ));
        assert!(matches!(
            Invite::from_link("brumm://invite/!!!"),
            Err(InviteError::Uri(UriError::Malformed))
        ));
    }
}
