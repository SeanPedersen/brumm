//! Signed HTTPS requests for optional alerts (direct messages, new contacts, calls). Nostr
//! retains delivery; an alert only says that something is waiting, never what.
//!
//! A recipient registers hashes of the sender keys it accepts alerts from: its contacts' inbox
//! keys, the inboxes of people whose answer it awaits, and one key per live invite of its own
//! ([`invite_sender_keys`]), which only holders of that invite can derive.

use std::{sync::LazyLock, time::Duration};

use anyhow::{Result, anyhow, ensure};
use nostr::event::FinalizeEvent;
use nostr::prelude::{Event, EventBuilder, Keys, Kind, PublicKey, Timestamp};
use serde::{Deserialize, Serialize};
use url::Url;

const REQUEST_KIND: Kind = Kind::Custom(26_641);
const MAX_REQUEST_AGE: u64 = 120;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
/// An error instead of a panic: shipping builds abort on panic, and push is optional.
static CLIENT: LazyLock<Result<reqwest::Client, String>> = LazyLock::new(|| {
    // Without a process-wide provider reqwest panics; an earlier install wins, which is fine.
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .build()
        .map_err(|error| error.to_string())
});

#[derive(Clone, Debug)]
pub struct Gateway(Url);

#[derive(Serialize, Deserialize)]
pub struct Request {
    audience: String,
    pub issued_ms: u64,
    pub operation: Operation,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Operation {
    Register {
        token: Option<String>,
        allowed_senders: Vec<String>,
    },
    Alert {
        recipient: PublicKey,
        delivery: String,
        /// Absent in requests of older clients: a message.
        #[serde(default)]
        kind: AlertKind,
    },
}

/// What an alert announces; the gateway turns it into a fixed generic text.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AlertKind {
    #[default]
    Message,
    /// Someone accepted our invite, or answered our invite or contact request.
    Contact,
    Call,
}

impl Gateway {
    pub fn configured() -> Option<Self> {
        let url = std::env::var("BRUMM_PUSH_URL").ok();
        Self::new(url.as_deref().or(option_env!("BRUMM_PUSH_URL"))?).ok()
    }

    pub fn new(url: &str) -> Result<Self> {
        let url = Url::parse(url)?;
        ensure!(
            url.scheme() == "https"
                && url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none(),
            "push gateway must be an HTTPS URL"
        );
        Ok(Self(url))
    }

    pub fn sign(&self, keys: &Keys, operation: Operation) -> Result<Event> {
        let request = Request {
            audience: self.0.to_string(),
            issued_ms: crate::clock::now_ms(),
            operation,
        };
        Ok(EventBuilder::new(REQUEST_KIND, serde_json::to_string(&request)?).finalize(keys)?)
    }

    pub fn verify(&self, event: &Event) -> Result<Request> {
        ensure!(event.kind == REQUEST_KIND, "unexpected event kind");
        let delta = Timestamp::now()
            .as_secs()
            .abs_diff(event.created_at.as_secs());
        ensure!(delta <= MAX_REQUEST_AGE, "expired push request");
        event.verify()?;
        let request: Request = serde_json::from_str(&event.content)?;
        ensure!(request.audience == self.0.as_str(), "wrong push audience");
        ensure!(
            request
                .issued_ms
                .div_euclid(1_000)
                .abs_diff(event.created_at.as_secs())
                <= 1,
            "invalid push timestamp"
        );
        Ok(request)
    }

    pub async fn post(&self, event: Event) -> Result<()> {
        let client = CLIENT
            .as_ref()
            .map_err(|error| anyhow!("push HTTP client unavailable: {error}"))?;
        client
            .post(self.0.clone())
            .header("content-type", "application/json")
            .body(serde_json::to_vec(&event)?)
            .send()
            .await?
            .error_for_status()?;
        Ok(())
    }
}

/// A receiver registers these hashes instead of sending its address book to the gateway.
pub fn sender_hash(recipient: &PublicKey, sender: &PublicKey) -> String {
    let mut hasher = blake3::Hasher::new_derive_key("brumm push allowed sender v1");
    hasher.update(recipient.as_bytes());
    hasher.update(sender.as_bytes());
    hasher.finalize().to_hex().to_string()
}

/// The key an invite's holder signs its "invite accepted" alert with: derived from the invite
/// secret, so the inviter can allow it in advance without knowing who will accept.
pub fn invite_sender_keys(secret: &crate::wire::InviteSecret) -> Keys {
    let derived = blake3::derive_key("brumm push invite sender v1", secret);
    Keys::new(
        nostr::prelude::SecretKey::from_slice(&derived)
            .expect("blake3 output is a valid secp256k1 key with overwhelming probability"),
    )
}

pub fn delivery_hash(recipient: &PublicKey, id: &crate::wire::EnvelopeId) -> String {
    let mut hasher = blake3::Hasher::new_derive_key("brumm push delivery v1");
    hasher.update(recipient.as_bytes());
    hasher.update(id);
    hasher.finalize().to_hex().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_bound_to_the_gateway_and_signed_content() -> Result<()> {
        let gateway = Gateway::new("https://push.example.net/v1/push")?;
        let other = Gateway::new("https://other.example.net/v1/push")?;
        let mut event = gateway.sign(
            &Keys::generate(),
            Operation::Register {
                token: None,
                allowed_senders: vec![],
            },
        )?;
        assert!(gateway.verify(&event).is_ok());
        assert!(other.verify(&event).is_err());
        event.content.push(' ');
        assert!(gateway.verify(&event).is_err());
        Ok(())
    }

    #[test]
    fn alerts_of_older_clients_are_messages() -> Result<()> {
        let recipient = Keys::generate().public_key();
        let old = format!(
            r#"{{"type":"alert","recipient":"{}","delivery":"ab"}}"#,
            recipient.to_hex()
        );
        let Operation::Alert { kind, .. } = serde_json::from_str(&old)? else {
            panic!("an alert");
        };
        assert_eq!(kind, AlertKind::Message);
        Ok(())
    }

    #[test]
    fn invite_sender_keys_depend_on_the_secret_only() {
        assert_eq!(
            invite_sender_keys(&[1; 16]).public_key(),
            invite_sender_keys(&[1; 16]).public_key()
        );
        assert_ne!(
            invite_sender_keys(&[1; 16]).public_key(),
            invite_sender_keys(&[2; 16]).public_key()
        );
    }

    /// Shipping builds abort on panic: a gateway that is down must only yield an error.
    #[tokio::test]
    async fn an_unreachable_gateway_is_an_error_not_a_panic() -> Result<()> {
        let gateway = Gateway::new("https://127.0.0.1:1/v1/push")?;
        let event = gateway.sign(
            &Keys::generate(),
            Operation::Register {
                token: None,
                allowed_senders: vec![],
            },
        )?;
        assert!(gateway.post(event).await.is_err());
        Ok(())
    }
}
