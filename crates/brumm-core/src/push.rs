//! Signed HTTPS requests for optional direct-message alerts. Nostr retains message delivery.

use std::{sync::LazyLock, time::Duration};

use anyhow::{Result, ensure};
use nostr::event::FinalizeEvent;
use nostr::prelude::{Event, EventBuilder, Keys, Kind, PublicKey, Timestamp};
use serde::{Deserialize, Serialize};
use url::Url;

const REQUEST_KIND: Kind = Kind::Custom(26_641);
const MAX_REQUEST_AGE: u64 = 120;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
static CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .build()
        .expect("static push HTTP configuration")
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
    },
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
        CLIENT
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
}
