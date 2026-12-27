# brumm

Decentralized, E2EE, P2P messenger. Desktop app (egui) + browser build (wasm) on top of iroh.
Protocol, storage, identity and milestone plan live in **SPEC.md**: read it before changing protocol, storage or identity code.
CLI/daemon protocol: **crates/brumm-cli/protocol.md**. Deploy: `deploy/`.

## Architecture (stable boundaries)
- `brumm-core`: no UI; async, network, storage. Actor loop (`node/`) is the sole owner of Store, DeviceCrypto and Transport.
- `brumm-host`: native glue for the app and headless hosts (profile lock, client, policy).
- `brumm-cli` + `python/`: headless bots/agents over a JSON-RPC daemon. Bots are ordinary user identities, one profile each.
- `brumm-audio`: native call/voice audio. `brumm-worker`: runs core in a Web Worker (browser). `brumm-app`: eframe UI (desktop + browser).
- Desktop (`cfg(desktop)`: Linux/macOS/Windows) is two processes of one binary (SPEC §17): `brumm --background`
  (`brumm-app/src/desktop/daemon/`: core, tray, notifications) and the window, a thin client over a local socket
  (`desktop/ipc/`, `bridge/remote.rs`). iOS runs the core in-process (`bridge/native.rs`).
- Pure protocol logic (groups, calls, reconcile, retention, voice format, backoff) is separate from node glue and unit tested without I/O.
- Every chat is keyed by `ConversationId { Direct(UserKey), Group(GroupId) }`. Notes = the conversation keyed by our own `UserKey`.

## Product decisions
- Transports: iroh direct (primary), public Nostr relays as offline mailbox (no own server). Browser is relay-only.
- E2EE: vodozemac Olm per device pair; groups use signed op log + HPKE rekeys (not MLS, see SPEC §14.9).
- Multi-device: signed `DeviceList`; any device holds the seed. Own devices converge via anti-entropy reconcile.
- **No passphrase or unlock screens** (Telegram-like). DB-at-rest encryption will come via an OS-keychain-held SQLCipher key, never a prompt. Until then the DB is plain SQLite; rely on OS disk encryption.
- Disappearing messages in 1:1: the shorter of both sides' wishes applies. Groups: admins set it.
- Markdown is always on in text messages; images are never fetched; raw HTML shows as typed.
- Touch is decided by the input, not the platform (`touch::is_touch_device`). Layout below the narrow breakpoint shows one pane.
- Desktop runs in the background by default (tray + system notifications with sender and text preview);
  ☰ "Keep running in background" off makes closing the window quit brumm.
- Open work: browser calls, echo cancellation, SQLCipher, autostart at login, notification clicks on macOS/Windows.

## Invariants: protocol & crypto
- Core ↔ UI only via `Command` / `Event`. The UI never blocks or awaits and never calls core directly.
- Wire types are postcard-serialized: change enums only by **appending** variants. Bump `INVITE_VERSION` / ALPN on breaking changes.
- Schema changes: bump `SCHEMA_VERSION` and add a migration step (pre-release schemas may be rejected).
- Never persist plaintext Olm state; always save the session after `seal`/`open` (`e2ee.rs` does this).
- Never re-encrypt an outbox entry on retry: resend the stored ciphertext (ratchet gap limit). Only exception: a single reseal after `Undecryptable`.
- Only answer `InvalidMessage` for a payload we refuse; it makes the sender drop the envelope for good. Local failures answer `TryLater`, undecryptable ones `Undecryptable`.
- Own-device-only payloads (transcripts, contact sync, history, and similar) must be rejected from contacts.
- Two processes must never share one profile DB (ratchets would diverge): `ProfileLock` is held for the core's whole life, including the shutdown drain.
- Deleted ids are tombstoned and never re-inserted (also when a delete overtakes its message).
- Message ids supplied by callers are idempotent: a known id is a no-op.
- Messages written on one device get strictly increasing `sent_at_ms`; ties would fall back to arrival order.
- Never drop an outbox envelope for a receiver-side problem. A refused envelope backs off on its own and must not block the queue behind it.
- Group units stay < 64 KiB; larger payloads travel as blobs or mailbox parts. Group peers are picked by last-seen, never purely at random.
- Relay rate limits: never retry fast; one shared pace per client, slow down on `rate-limited:`.
- The mailbox "fetch since" mark never moves past our own clock.
- Core code uses `n0_future::{task::spawn, time}`, never `tokio::spawn` / `tokio::time` / `std::time::Instant` (wasm compatibility).
- The node actor stays non-blocking: network work goes in spawned tasks and returns via `Outcome` messages; no shared mutable state.
- Browser: relay addresses are normalized without the DNS root dot (WebKit); a ticket is only issued with a relay address.

## Invariants: UI
- `AppState` is mutated only via `apply(Event)`.
- Window the open chat: lay out only rows near the viewport; off-screen rows keep estimated heights. Very long plain notes shape only visible lines.
- No visual shift when rows appear above the view: adjust the scroll offset by the same height in the same frame.
- Bound every cache (selected conversation only, LRU with entry and byte caps). Large originals stay in the DB.
- Mouse drag inside a bubble selects its text, double-click a word, triple-click all; double-click beside the text reacts ❤ (`ui/text_selection.rs`: positions are block + byte, so they survive relayout
  and windowing); crossing into another message selects whole messages. Touch drags only scroll.
- Gesture handlers read `pointer.interact_pos()`, not `latest_pos()`.
- On the web, the send button needs a DOM overlay and the composer needs touch-event-time focus (iOS keyboard/clipboard rules). Don't remove them.
- Dialogs use `theme::dialog` and must fit a phone-sized screen (tests render at 360 × 740).
- Desktop: closing the window ends only the window process; the daemon owns the drain (quit gives up socket and
  daemon lock first, keeps the profile lock until drained). iOS: never keep a strong `Command` sender outside
  `CoreBridge`: the core stops only when the channel closes.
- Window ↔ daemon: nothing crosses the socket before the mutual `ipc-token` proof; a window only gets events from
  its `Ready` on (`Command::Resync`); a daemon of another build answers `Outdated` and quits.
- The daemon owns the tray and needs the main thread on macOS/Windows (winit loop); its tokio runtime runs on a thread.
- Vendored patches (`vendor/egui-winit`, `vendor/eframe`, marked "brumm patch") are load-bearing: Wayland link opening, Ctrl+V file paste, iOS autocorrect context, iOS soft-keyboard Return → `Key::Enter`, `eframe::take_resumed` / `on_suspended` (iOS back from / going to the background → `Command::Resume` / `Background`), exit right after the root window closes.
- Emoji: the system color emoji font goes after text fonts and before discovered fallbacks. iOS
  draws them with CoreText instead (egui cannot decode Apple's `emjc` bitmaps).

## Startup & memory
Target: window in ~100 ms, private memory in the tens of MB. Keep it that way.
- Renderer is glow/OpenGL (`default-features = false`). Do not re-enable wgpu/Vulkan.
- `Event::Ready` must never wait for the network. Transport binds lazily; mailbox startup and outbox flush happen after Ready.
- Never load every conversation at startup: one preview per chat for the sidebar; opening a chat loads only its newest page, older pages on demand. File bodies are read only up to their head, never the data.
- Last opened chat is a single `meta` row, restored without loading history.
- Window size lives in a tiny file in the profile dir, not SQLite. Do not enable eframe's `persistence` feature.
- Large photos get a background-decoded preview (stored, reused); the UI keeps only the preview.
- SQLite: `WAL` + `synchronous = NORMAL`; the schema batch only runs when `user_version` differs. Prefer keyed single-row lookups over scans.
- Shipping: `cargo build --profile dist`. `cargo build --release` is the fast local profile.

## Code conventions
- Only use safe Rust. Exceptions, all iOS only: the C entry point (`ios_entry.rs`), CoreText emoji
  (`ui/apple_emoji.rs`) and the file picker call (`ui/files/ios_dialog.rs`). A new `unsafe` needs
  the user's OK; none may parse network bytes.
- Names for constants, no magic numbers. Module doc comment at the top of every file.
- Rust 2024. Keep modules small and single-purpose; pure logic separate from I/O.
- Tests mirror the layers: pure unit tests, local e2e through the `TestNode` harness (in-memory Nostr relay), ignored internet tests for real networks.

## Commands
```
cargo test                                   # unit + local e2e (core, host, app)
cargo test -p brumm-cli                      # CLI + daemon (not a default member)
cargo test -p brumm-core --test network -- --ignored   # needs internet
cargo clippy --all-targets
cargo clippy -p brumm-app -p brumm-worker --target wasm32-unknown-unknown
(cd python && uv run --group dev pytest)     # needs `cargo build -p brumm-cli` first
(cd crates/brumm-app && trunk serve)         # browser build: http://localhost:8080/?profile=alice
cargo run -- --profile alice                 # separate data dir per profile (starts `--background` for it)
cargo run -- --profile bob                   # 2nd instance to chat locally
scripts/install-desktop.sh [binary]          # user-level desktop entry + hicolor icon + copy to ~/.local/bin/brumm
scripts/mac-build.sh [release|dist]          # macOS: build + Brumm.app bundle (Info.plist, .icns, ad-hoc sign) → /Applications
deploy/tablet.sh [user@host]                # aarch64 Linux: cross-build (dist, in a container), install over SSH
deploy/deploy.sh                             # web client: trunk --release, rsync, docker compose on the host
```
**Web deploy** (`deploy/`): a static Caddy container (`docker-compose.yml`, `Caddyfile`) joins an
existing Docker network behind a TLS-terminating proxy/tunnel; no host port. Host, directory,
network and URL live only in the gitignored `deploy/.env` (template: `.env.example`). The repo
is public: never commit host names, paths or keys. Caching: trunk-hashed assets are immutable,
`index.html` and the fixed-name worker files are revalidated (`no-store` for the worker `.js`,
since Cloudflare rewrites `no-cache` on `.js`), so a new UI never meets an old worker.
`index.html` passes Rust's default wasm features to `wasm-opt` (`data-wasm-opt-params`);
without them it rejects the bulk-memory ops that current rustc emits.
Data dir: `~/.local/share/brumm/profiles/<profile>/` (Linux): `brumm.db`, `window-size`, `brumm.<date>.log` (daemon /
core) and `brumm-window.<date>.log` (`logging.rs`: daily rotation, last 7 kept, same `RUST_LOG` filter as stdout; not
removed by Log out), `brumm.sock` + `ipc-token` (window link, `0600`), `daemon.lock`, `background` (`off` or absent).

## Stack
Rust 2024 · iroh 1.7 (post-quantum X25519MLKEM768 handshake by default) · iroh-gossip · hpke · chacha20poly1305 · eframe/egui 0.37 · pulldown-cmark 0.13 · tokio · rusqlite (bundled) · postcard · ed25519-dalek 3 ·
bip39 · blake3 · qrcode · jiff. vodozemac 0.11 · nostr-sdk / nostr 0.45 (NIP-44; `local-relay` for tests) · ksni + zbus 5 (Linux tray,
notifications) · tray-icon + notify-rust (macOS/Windows). Planned: keyring + SQLCipher (M5).
