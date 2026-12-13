//! Receives signed Brumm push requests and forwards authorized generic alerts to APNs: new
//! messages, new contacts and incoming calls, never their content or sender.

mod apns;
mod registrations;

use std::sync::{Arc, Mutex};

use anyhow::Result;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::post,
};
use brumm_core::{
    clock::now_ms,
    push::{Gateway, Operation, sender_hash},
};
use nostr::prelude::Event;
use registrations::Registrations;

const MAX_REQUEST_BYTES: usize = 160 * 1024;
const MAX_SENDERS: usize = 2_000;

struct App {
    gateway: Gateway,
    apns: apns::Apns,
    registrations: Mutex<Registrations>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let gateway = Gateway::new(&std::env::var("BRUMM_PUSH_URL")?)?;
    let app = Arc::new(App {
        gateway,
        apns: apns::Apns::from_env()?,
        registrations: Mutex::new(Registrations::open(&std::env::var("BRUMM_PUSH_DB")?)?),
    });
    let listen = std::env::var("BRUMM_PUSH_BIND").unwrap_or_else(|_| "127.0.0.1:8080".into());
    let router = Router::new()
        .route("/v1/push", post(handle))
        .layer(DefaultBodyLimit::max(MAX_REQUEST_BYTES))
        .with_state(app);
    axum::serve(tokio::net::TcpListener::bind(listen).await?, router).await?;
    Ok(())
}

async fn handle(State(app): State<Arc<App>>, Json(event): Json<Event>) -> StatusCode {
    let request = match app.gateway.verify(&event) {
        Ok(request) => request,
        Err(error) => {
            eprintln!("refused request: {error}");
            return StatusCode::UNAUTHORIZED;
        }
    };
    // Operation and outcome only: no keys, tokens or hashes in the log.
    let operation = match &request.operation {
        Operation::Register { token: None, .. } => "unregister",
        Operation::Register { .. } => "register",
        Operation::Alert { .. } => "alert",
    };
    let status = match apply(&app, event, request.operation, request.issued_ms).await {
        Ok(status) => status,
        Err(error) => {
            eprintln!("{operation} failed: {error:#}");
            StatusCode::SERVICE_UNAVAILABLE
        }
    };
    eprintln!("{operation} -> {}", status.as_u16());
    status
}

async fn apply(
    app: &App,
    event: Event,
    operation: Operation,
    issued_ms: u64,
) -> Result<StatusCode> {
    match operation {
        Operation::Register {
            token,
            allowed_senders,
        } => {
            if allowed_senders.len() > MAX_SENDERS
                || !allowed_senders.iter().all(|key| hex(key, 64))
                || token.as_deref().is_some_and(|value| !valid_token(value))
            {
                return Ok(StatusCode::BAD_REQUEST);
            }
            app.registrations
                .lock()
                .expect("registration lock")
                .register(
                    &event.pubkey.to_hex(),
                    token.as_deref(),
                    &allowed_senders,
                    i64::try_from(issued_ms)?,
                )?;
        }
        Operation::Alert {
            recipient,
            delivery,
            kind,
        } => {
            if !hex(&delivery, 64) {
                return Ok(StatusCode::BAD_REQUEST);
            }
            let inbox = recipient.to_hex();
            let sender = sender_hash(&recipient, &event.pubkey);
            let token = app
                .registrations
                .lock()
                .expect("registration lock")
                .reserve(&inbox, &sender, &delivery, i64::try_from(now_ms() / 1_000)?)?;
            let Some(token) = token else {
                return Ok(StatusCode::NO_CONTENT);
            };
            match app.apns.alert(&token, kind).await? {
                apns::Response::Accepted => {}
                apns::Response::Inactive => {
                    app.registrations
                        .lock()
                        .expect("registration lock")
                        .deactivate_if_current(&inbox, &token)?;
                }
                apns::Response::Rejected => return Ok(StatusCode::BAD_GATEWAY),
            }
        }
    }
    Ok(StatusCode::NO_CONTENT)
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_token(value: &str) -> bool {
    value.len() >= 32
        && value.len() <= 512
        && value.len().is_multiple_of(2)
        && hex(value, value.len())
}
