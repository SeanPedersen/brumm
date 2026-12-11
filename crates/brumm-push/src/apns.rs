//! APNs alert transport with a cached ES256 provider token.

use std::{path::Path, sync::Mutex, time::Duration};

use anyhow::{Context, Result};
use brumm_core::clock::now_ms;
use data_encoding::{BASE64, BASE64URL_NOPAD};
use ring::{
    rand::SystemRandom,
    signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair},
};
use serde_json::json;

const TOKEN_AGE_SECONDS: u64 = 45 * 60;
const ALERT_EXPIRY_SECONDS: u64 = 60 * 60;

pub struct Apns {
    client: reqwest::Client,
    endpoint: &'static str,
    team: String,
    key_id: String,
    topic: String,
    key: EcdsaKeyPair,
    token: Mutex<Option<(u64, String)>>,
}

pub enum Response {
    Accepted,
    Inactive,
    Rejected,
}

impl Apns {
    pub fn from_env() -> Result<Self> {
        let path = std::env::var("APNS_KEY_PATH")?;
        let pem = std::fs::read_to_string(Path::new(&path))?;
        let encoded: String = pem
            .lines()
            .filter(|line| !line.starts_with("-----"))
            .collect();
        let key = BASE64.decode(encoded.as_bytes())?;
        let mode = std::env::var("APNS_ENVIRONMENT")?;
        let endpoint = match mode.as_str() {
            "development" => "https://api.sandbox.push.apple.com",
            "production" => "https://api.push.apple.com",
            _ => anyhow::bail!("APNS_ENVIRONMENT must be development or production"),
        };
        Ok(Self {
            client: reqwest::Client::builder()
                .https_only(true)
                .http2_prior_knowledge()
                .timeout(Duration::from_secs(8))
                .build()?,
            endpoint,
            team: std::env::var("APNS_TEAM_ID")?,
            key_id: std::env::var("APNS_KEY_ID")?,
            topic: std::env::var("APNS_TOPIC")?,
            key: EcdsaKeyPair::from_pkcs8(
                &ECDSA_P256_SHA256_FIXED_SIGNING,
                &key,
                &SystemRandom::new(),
            )
            .map_err(|_| {
                anyhow::anyhow!("APNS_KEY_PATH must contain an Apple P-256 PKCS#8 private key")
            })?,
            token: Mutex::new(None),
        })
    }

    fn authorization(&self, now: u64) -> Result<String> {
        let mut token = self.token.lock().expect("APNs token lock");
        if let Some((issued, value)) = token.as_ref()
            && now.saturating_sub(*issued) < TOKEN_AGE_SECONDS
        {
            return Ok(value.clone());
        }
        let header = BASE64URL_NOPAD.encode(&serde_json::to_vec(
            &json!({"alg": "ES256", "kid": self.key_id}),
        )?);
        let claims =
            BASE64URL_NOPAD.encode(&serde_json::to_vec(&json!({"iss": self.team, "iat": now}))?);
        let input = format!("{header}.{claims}");
        let signature = self
            .key
            .sign(&SystemRandom::new(), input.as_bytes())
            .map_err(|_| anyhow::anyhow!("could not sign APNs token"))?;
        let value = format!("{input}.{}", BASE64URL_NOPAD.encode(signature.as_ref()));
        *token = Some((now, value.clone()));
        Ok(value)
    }

    pub async fn alert(&self, device_token: &str) -> Result<Response> {
        let now = now_ms() / 1_000;
        let response = self.client.post(format!("{}/3/device/{device_token}", self.endpoint))
            .bearer_auth(self.authorization(now)?)
            .header("apns-topic", &self.topic)
            .header("apns-push-type", "alert")
            .header("apns-priority", "10")
            .header("apns-expiration", (now + ALERT_EXPIRY_SECONDS).to_string())
            .header("content-type", "application/json")
            .body(r#"{"aps":{"alert":{"title":"Brumm","body":"New Brumm message"},"sound":"default"}}"#)
            .send().await.context("APNs request failed")?;
        Ok(match response.status().as_u16() {
            200 => Response::Accepted,
            410 => Response::Inactive,
            _ => {
                eprintln!("APNs returned {}", response.status());
                Response::Rejected
            }
        })
    }
}
