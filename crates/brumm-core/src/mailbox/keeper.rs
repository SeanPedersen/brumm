//! Keeps the mailbox's subscriptions on every connected relay, and tells the node when a relay
//! comes (back) up.
//!
//! nostr-sdk drops a subscription whose REQ could not be sent (the relay was not connected yet:
//! no network at launch, a phone just back from the background) and resubscribes only the ones
//! it kept, so a mailbox started offline would never hear a letter that session. The keeper
//! looks every [`CHECK_INTERVAL`] and subscribes each of our connected relays to every wanted
//! filter it lacks (relays added only to post to others are left alone: letters for us, and group
//! letters, always reach our own relays). A relay that came up also lets posts that failed meanwhile go out at once instead of
//! after their backoff.

use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, Weak},
    time::Duration,
};

use nostr_sdk::prelude::{Filter, RelayUrl, SubscriptionId};

use super::Mailbox;

const CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// The filters the mailbox listens with, by subscription id.
pub(super) type Wanted = Mutex<HashMap<SubscriptionId, Filter>>;

/// Runs until the mailbox is dropped.
pub(super) fn spawn(mailbox: Weak<Mailbox>) {
    n0_future::task::spawn(async move {
        let mut connected: HashSet<RelayUrl> = HashSet::new();
        loop {
            n0_future::time::sleep(CHECK_INTERVAL).await;
            let Some(mailbox) = mailbox.upgrade() else {
                return;
            };
            if check(&mailbox, &mut connected).await
                && let Some(callback) = &*mailbox.relays_up.lock().expect("lock poisoned")
            {
                callback();
            }
        }
    });
}

/// Subscribes connected relays to what they lack; true if one came up since the last check.
async fn check(mailbox: &Mailbox, connected: &mut HashSet<RelayUrl>) -> bool {
    let wanted: Vec<(SubscriptionId, Filter)> = mailbox
        .wanted
        .lock()
        .expect("lock poisoned")
        .iter()
        .map(|(id, filter)| (id.clone(), filter.clone()))
        .collect();
    let mut came_up = false;
    for (url, relay) in mailbox.client.relays().await {
        if !mailbox.relays.iter().any(|own| is_same_relay(own, &url)) {
            continue;
        }
        if !relay.status().is_connected() {
            connected.remove(&url);
            continue;
        }
        came_up |= connected.insert(url.clone());
        for (id, filter) in &wanted {
            if relay.subscription(id).await.is_some() {
                continue;
            }
            match relay.subscribe(filter.clone()).with_id(id.clone()).await {
                Ok(_) => tracing::info!(%url, %id, "mailbox subscription restored"),
                Err(err) => tracing::debug!(%url, %id, ?err, "could not restore subscription"),
            }
        }
    }
    came_up
}

/// Our relays are configured as text; nostr-sdk normalizes the URL (a trailing slash).
fn is_same_relay(own: &str, url: &RelayUrl) -> bool {
    own.trim_end_matches('/') == url.as_str().trim_end_matches('/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_relays_match_their_normalized_urls() {
        let url = RelayUrl::parse("wss://nos.lol").unwrap();
        assert!(is_same_relay("wss://nos.lol", &url));
        assert!(is_same_relay("wss://nos.lol/", &url));
        assert!(!is_same_relay("wss://relay.damus.io", &url));
    }
}
