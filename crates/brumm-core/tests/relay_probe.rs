//! Probes public Nostr relays for what the mailbox needs (SPEC.md §8), through the real
//! `Mailbox` post and receive path: a kind-1059 letter from a fresh key with a NIP-40
//! expiration, accepted without auth or payment, delivered live, and still stored for a
//! subscriber that connects later. A small letter and a letter in parts (each event close to
//! the 64 KiB cap, sent as a burst) are checked separately. Run before changing the relay pool:
//! `cargo test -p brumm-core --test relay_probe -- --ignored --nocapture`

use std::time::{Duration, Instant};

use brumm_core::{
    crypto::Sealed,
    mailbox::{self, Mailbox, MailboxDelivery},
};
use tokio::sync::mpsc;

/// Relays considered for the pool, from the NIP-11 survey in issue #36.
const CANDIDATES: &[&str] = &[
    "wss://relay.damus.io",
    "wss://nos.lol",
    "wss://relay.primal.net",
    "wss://nostr.mom",
    "wss://offchain.pub",
    "wss://nostr.bitcoiner.social",
    "wss://relay.nos.social",
    "wss://relay.nostrplebs.com",
    "wss://nostr.data.haus",
];

const SMALL_LETTER_BYTES: usize = 512;
/// Base64, NIP-44 and base64 again grow a letter about 2.2×: ≈ 31 KB on the wire.
const MEDIUM_LETTER_BYTES: usize = 14 * 1024;
/// The mailbox's single-letter limit (24.5 KiB): ≈ 55 KB on the wire.
const MAX_LETTER_BYTES: usize = 24 * 1024 + 512;
/// Three parts: each event is near the per-event cap, and they leave as a burst.
const PARTED_LETTER_BYTES: usize = 3 * 24 * 1024;
const POST_TIMEOUT: Duration = Duration::from_secs(60);
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(30);
/// How far back the late subscriber asks for stored letters.
const STORED_LOOKBACK_SECS: u64 = 10 * 60;
const CHANNEL_CAPACITY: usize = 16;
/// Relays never see it; any valid Olm message type works.
const OLM_MESSAGE_TYPE: u8 = 1;

#[derive(Debug, Clone, Copy)]
enum LetterSize {
    Small,
    /// One event just under 32 KiB, a cap some relays put on gift wraps.
    Medium,
    /// One event at the largest single-letter size.
    Max,
    Parted,
}

impl LetterSize {
    const ALL: [Self; 4] = [Self::Small, Self::Medium, Self::Max, Self::Parted];

    fn bytes(self) -> usize {
        match self {
            Self::Small => SMALL_LETTER_BYTES,
            Self::Medium => MEDIUM_LETTER_BYTES,
            Self::Max => MAX_LETTER_BYTES,
            Self::Parted => PARTED_LETTER_BYTES,
        }
    }
}

#[derive(Debug, Default)]
struct Report {
    posted: bool,
    live: bool,
    stored: bool,
    elapsed: Duration,
    error: Option<String>,
}

impl Report {
    fn passed(&self) -> bool {
        self.posted && self.live && self.stored
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs internet"]
async fn candidate_relays_store_and_deliver_letters() {
    let per_relay = join_all(CANDIDATES.iter().map(|relay| probe_relay(relay))).await;
    let cases: Vec<(&str, LetterSize)> = CANDIDATES
        .iter()
        .flat_map(|relay| LetterSize::ALL.map(|size| (*relay, size)))
        .collect();
    let reports: Vec<Report> = per_relay.into_iter().flatten().collect();

    println!(
        "\n{:<32} {:<7} {:>6} {:>6} {:>6} {:>6}  error",
        "relay", "letter", "posted", "live", "stored", "secs"
    );
    for ((relay, size), report) in cases.iter().zip(&reports) {
        println!(
            "{relay:<32} {:<7} {:>6} {:>6} {:>6} {:>6.1}  {}",
            format!("{size:?}"),
            mark(report.posted),
            mark(report.live),
            mark(report.stored),
            report.elapsed.as_secs_f32(),
            report.error.as_deref().unwrap_or(""),
        );
    }

    let failed_defaults: Vec<String> = cases
        .iter()
        .zip(&reports)
        .filter(|((relay, _), report)| mailbox::DEFAULT_RELAYS.contains(relay) && !report.passed())
        .map(|((relay, size), _)| format!("{relay} ({size:?})"))
        .collect();
    assert!(
        failed_defaults.is_empty(),
        "default relays failed the probe: {failed_defaults:?}"
    );
}

/// Probes relays concurrently, so one slow relay does not delay the verdict on another.
async fn join_all<F: Future<Output = Vec<Report>> + Send + 'static>(
    probes: impl Iterator<Item = F>,
) -> Vec<Vec<Report>> {
    let handles: Vec<_> = probes.map(tokio::spawn).collect();
    let mut reports = Vec::with_capacity(handles.len());
    for handle in handles {
        reports.push(handle.await.unwrap_or_else(|err| {
            LetterSize::ALL
                .map(|_| Report {
                    error: Some(format!("probe panicked: {err}")),
                    ..Report::default()
                })
                .into()
        }));
    }
    reports
}

/// One letter size after another: relays limit connections per IP, and parallel probes of
/// one relay would fail for that instead of for the letter.
async fn probe_relay(relay: &'static str) -> Vec<Report> {
    let mut reports = Vec::with_capacity(LetterSize::ALL.len());
    for size in LetterSize::ALL {
        reports.push(probe(relay, size).await);
    }
    reports
}

async fn probe(relay: &'static str, size: LetterSize) -> Report {
    let started = Instant::now();
    let mut report = Report::default();
    if let Err(err) = run_probe(relay, size, &mut report).await {
        report.error = Some(format!("{err:#}"));
    }
    report.elapsed = started.elapsed();
    report
}

async fn run_probe(relay: &str, size: LetterSize, report: &mut Report) -> anyhow::Result<()> {
    let relays = vec![relay.to_owned()];
    let receiver_secret = random_secret();
    let posted_after_secs = now_secs();

    let (receiver, mut deliveries) = start_mailbox(&receiver_secret, &relays, None).await?;
    let (sender, _) = start_mailbox(&random_secret(), &relays, None).await?;
    let to = mailbox::address(&receiver_secret, relays.clone());
    let from = iroh::SecretKey::generate().public();
    let letter = sealed(size.bytes());

    tokio::time::timeout(POST_TIMEOUT, sender.post(&to, from, letter.clone()))
        .await
        .map_err(|_| anyhow::anyhow!("post timed out"))??;
    report.posted = true;

    report.live = receives(&mut deliveries, &letter).await;
    receiver.shutdown().await;
    sender.shutdown().await;

    let since = posted_after_secs.saturating_sub(STORED_LOOKBACK_SECS);
    let (late, mut stored) = start_mailbox(&receiver_secret, &relays, Some(since)).await?;
    report.stored = receives(&mut stored, &letter).await;
    late.shutdown().await;
    Ok(())
}

async fn start_mailbox(
    device_secret: &[u8; 32],
    relays: &[String],
    since_secs: Option<u64>,
) -> anyhow::Result<(std::sync::Arc<Mailbox>, mpsc::Receiver<MailboxDelivery>)> {
    let (deliveries_tx, deliveries) = mpsc::channel(CHANNEL_CAPACITY);
    let (group_tx, _group_letters) = mpsc::channel(CHANNEL_CAPACITY);
    let mailbox =
        Mailbox::start(device_secret, relays, since_secs, deliveries_tx, group_tx).await?;
    Ok((mailbox, deliveries))
}

/// Whether `expected` arrives before the timeout.
async fn receives(deliveries: &mut mpsc::Receiver<MailboxDelivery>, expected: &Sealed) -> bool {
    let deadline = tokio::time::Instant::now() + DELIVERY_TIMEOUT;
    loop {
        let Ok(Some(delivery)) = tokio::time::timeout_at(deadline, deliveries.recv()).await else {
            return false;
        };
        if delivery.sealed == *expected {
            return true;
        }
    }
}

/// A distinct payload per probe, so a letter left over from an earlier run never
/// counts as delivered.
fn sealed(len: usize) -> Sealed {
    let salt = random_secret();
    Sealed {
        message_type: OLM_MESSAGE_TYPE,
        ciphertext: salt.iter().copied().cycle().take(len).collect(),
    }
}

fn random_secret() -> [u8; 32] {
    iroh::SecretKey::generate().to_bytes()
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after 1970")
        .as_secs()
}

fn mark(ok: bool) -> &'static str {
    if ok { "yes" } else { "NO" }
}
