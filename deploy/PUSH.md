# Brumm push

The optional gateway sends a generic APNs alert after a configured native sender successfully posts to an iOS device's Nostr mailbox: a direct chat message ("New Brumm message"), the answer to an invite or contact request ("You have a new Brumm contact"), or a call offer ("Incoming Brumm call", expires after a minute). The alert never names the sender or the content. A sender does not wait for its direct attempt to an iOS device to fail: when no direct ack came within 2 s, it posts to the mailbox and alerts.

A device registers the sender keys it accepts alerts from, as recipient-scoped hashes: its contacts' inbox keys, the inbox keys of devices whose answer it awaits (an invite it accepted, a contact request it sent), and one key per live invite of its own, derived from the invite secret (`push::invite_sender_keys`), so whoever accepts the invite can alert the inviter without being known in advance. The registration is sent again whenever that set changes. Contact requests themselves do not alert: their sender is not known in advance. It receives signed requests, recipient inbox keys, stable delivery hashes, APNs tokens, and recipient-scoped hashes of authorized sender inbox keys. It does not receive messages or their decryption keys. The gateway can correlate requests with sender inbox keys and recipient activity. HTTP and reverse-proxy logs should exclude request bodies.

## Run the development gateway

Build with `cargo build --locked --release -p brumm-push`. Run the binary on a host with a persistent, private data directory. Expose `/v1/push` over HTTPS through a reverse proxy, forward only that route to the loopback listener, and apply an IP request limit at the proxy. Use separate gateway instances and databases for development and production.

Set these variables in the service environment.

| Variable | Development value |
| --- | --- |
| `BRUMM_PUSH_URL` | Full public HTTPS URL ending in `/v1/push` |
| `BRUMM_PUSH_DB` | Private, persistent path to the registration database |
| `BRUMM_PUSH_BIND` | Defaults to `127.0.0.1:8080` |
| `APNS_ENVIRONMENT` | `development` |
| `APNS_TEAM_ID` | `F8G5J99DRV` |
| `APNS_TOPIC` | `io.github.seanpedersen.brumm` |
| `APNS_KEY_ID` | Key identifier from the Apple Developer portal |
| `APNS_KEY_PATH` | Path to the APNs `.p8` private key, readable by the service user |

Treat the database like credentials because it holds device tokens. Use a restrictive umask and keep the APNs key out of the repo.

## Deploy next to the web client

`deploy/push.sh` cross-builds the gateway in a container and runs it as the `push` service of `deploy/docker-compose.yml` on the web client's Docker host. The web server forwards `/v1/push` to it, so it shares the existing TLS proxy and hostname. Fill in the push block of `deploy/.env` (see `.env.example`); `APNS_KEY_FILE` is the local `.p8` path, copied to the host only. Add an IP request limit at the proxy (for example a Cloudflare rate-limiting rule on `/v1/push`). TestFlight and App Store builds use `APNS_ENVIRONMENT=production`.

## Test on a physical iPhone

Apps get the gateway URL at build time: `crates/brumm-core/build.rs` takes `BRUMM_PUSH_URL` from the environment, else `PUSH_URL` from `deploy/.env`. A running app also honours `BRUMM_PUSH_URL` in its environment.

1. Enable Push Notifications on the Apple App ID and sign the iOS app for development. Build with `ios-egui/build.sh device`.
2. Run an updated desktop Brumm, for example `cargo run -- --profile <name>`. Use a separate Brumm identity that is a contact of the iPhone.
3. On the iPhone, open Brumm and allow notifications when asked (Settings → Notifications later). After linking, reopen once with the contact and its current device list present. Lock the phone or quit Brumm.
4. Send a message from the desktop contact. Verify one generic alert appears, then tap it and verify Brumm syncs the message. Disable notifications in iOS Settings and verify reopening still syncs.
5. For TestFlight, use the Release entitlement and a production APNs gateway. Repeat the test against that build.
