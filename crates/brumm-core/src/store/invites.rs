//! How strangers become contacts (SPEC.md §5): the handshake state in both directions.
//!
//! - `invites`: our own invite secrets; each works for anyone until it expires.
//! - `pending_hellos` (schema v23): Hellos we sent, for an invite we accepted or a contact
//!   request with a card, waiting for the answer, with the outbound Olm session (pickled, never
//!   plaintext). The Hello may sit in a mailbox, so the answer can take days.
//! - `contact_requests` (schema v22): requests we received through an introduction, waiting for
//!   the user's Accept or Decline, with the inbound session their message opened.

use anyhow::Result;
use iroh::EndpointId;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::Store;
use crate::{
    identity::{DeviceCert, Profile, UserKey},
    wire,
};

pub(super) const INVITES_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS invites (
    secret        BLOB PRIMARY KEY,
    created_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS pending_hellos (
    device_id     BLOB PRIMARY KEY,
    target        BLOB NOT NULL,
    session       TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    posted        INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS contact_requests (
    user_key       BLOB PRIMARY KEY,
    device_id      BLOB NOT NULL,
    profile        BLOB NOT NULL,
    introducer     BLOB NOT NULL,
    session        TEXT NOT NULL,
    received_at_ms INTEGER NOT NULL
);
";

/// v21 and v22 stored pending hellos in older encodings; their few rows are dropped on upgrade.
pub(super) const OLD_PENDING_HELLOS: &str = "DROP TABLE IF EXISTS pending_hellos;";
pub(super) const OLD_PENDING_HELLO_VERSIONS: [i64; 2] = [21, 22];

/// Whom a Hello went to: the device that must answer, as we know it before it does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloTarget {
    pub display_name: String,
    pub device_cert: DeviceCert,
    /// The device's mailbox inbox key: its answer may come with a push alert signed by it.
    pub inbox_key: [u8; 32],
    /// A contact request with a card (else an invite we accepted).
    pub introduced: bool,
}

impl HelloTarget {
    pub fn user_key(&self) -> UserKey {
        self.device_cert.user_key
    }

    pub fn device_id(&self) -> EndpointId {
        self.device_cert.device_id
    }
}

/// A Hello waiting for its answer.
#[derive(Debug, Clone)]
pub struct PendingHello {
    pub target: HelloTarget,
    /// The pickled outbound session the answer opens.
    pub session: String,
    pub created_at_ms: u64,
    /// The Hello was handed over: it waits in a mailbox, or for the user to accept a request.
    pub posted: bool,
}

/// A contact request waiting for the user.
#[derive(Debug, Clone)]
pub struct ContactRequestRow {
    pub profile: Profile,
    /// The requester's device that sent it, which gets the answer.
    pub device_id: EndpointId,
    pub introducer: UserKey,
    /// The pickled inbound session its message opened.
    pub session: String,
    pub received_at_ms: u64,
}

impl Store {
    pub fn add_invite(&self, secret: &wire::InviteSecret, now_ms: u64) -> Result<()> {
        self.db.execute(
            "INSERT INTO invites (secret, created_at_ms) VALUES (?1, ?2)",
            params![secret.as_slice(), now_ms as i64],
        )?;
        Ok(())
    }

    /// When the invite with this secret was created; `None` if it is unknown.
    /// Secrets of the invites created since `since_ms` (still usable). Push only.
    #[cfg_attr(target_family = "wasm", allow(dead_code))]
    pub fn invite_secrets(&self, since_ms: u64) -> Result<Vec<wire::InviteSecret>> {
        let mut statement = self
            .db
            .prepare("SELECT secret FROM invites WHERE created_at_ms >= ?1")?;
        let secrets = statement
            .query_map(params![since_ms as i64], |row| row.get::<_, Vec<u8>>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(secrets
            .into_iter()
            .filter_map(|secret| wire::InviteSecret::try_from(secret.as_slice()).ok())
            .collect())
    }

    pub fn invite_created_at(&self, secret: &wire::InviteSecret) -> Result<Option<u64>> {
        Ok(self
            .db
            .query_row(
                "SELECT created_at_ms FROM invites WHERE secret = ?1",
                params![secret.as_slice()],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .map(|created| created as u64))
    }

    /// Forgets invites created before `before_ms`.
    pub fn purge_invites(&self, before_ms: u64) -> Result<()> {
        self.db.execute(
            "DELETE FROM invites WHERE created_at_ms < ?1",
            params![before_ms as i64],
        )?;
        Ok(())
    }

    // ── pending hellos ──────────────────────────────────────────────────────

    /// Records a Hello sent; a newer one to the same device replaces it.
    pub fn save_pending_hello(
        &self,
        target: &HelloTarget,
        session: &str,
        created_at_ms: u64,
    ) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO pending_hellos (device_id, target, session, created_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                target.device_id().as_bytes().as_slice(),
                wire::encode(target),
                session,
                created_at_ms as i64
            ],
        )?;
        Ok(())
    }

    pub fn pending_hello(&self, device: &EndpointId) -> Result<Option<PendingHello>> {
        let row = self
            .db
            .query_row(
                "SELECT target, session, created_at_ms, posted FROM pending_hellos
                 WHERE device_id = ?1",
                params![device.as_bytes().as_slice()],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, bool>(3)?,
                    ))
                },
            )
            .optional()?;
        row.map(|(target, session, created_at_ms, posted)| {
            Ok(PendingHello {
                target: wire::decode(&target)?,
                session,
                created_at_ms: created_at_ms as u64,
                posted,
            })
        })
        .transpose()
    }

    /// Saves the session again after it decrypted something.
    pub fn update_pending_hello_session(&self, device: &EndpointId, session: &str) -> Result<()> {
        self.db.execute(
            "UPDATE pending_hellos SET session = ?2 WHERE device_id = ?1",
            params![device.as_bytes().as_slice(), session],
        )?;
        Ok(())
    }

    pub fn mark_hello_posted(&self, device: &EndpointId) -> Result<()> {
        self.db.execute(
            "UPDATE pending_hellos SET posted = 1 WHERE device_id = ?1",
            params![device.as_bytes().as_slice()],
        )?;
        Ok(())
    }

    pub fn delete_pending_hello(&self, device: &EndpointId) -> Result<()> {
        self.db.execute(
            "DELETE FROM pending_hellos WHERE device_id = ?1",
            params![device.as_bytes().as_slice()],
        )?;
        Ok(())
    }

    /// Every pending Hello, oldest first; those created before `before_ms` are dropped first.
    pub fn pending_hellos(&self, before_ms: u64) -> Result<Vec<PendingHello>> {
        self.db.execute(
            "DELETE FROM pending_hellos WHERE created_at_ms < ?1",
            params![before_ms as i64],
        )?;
        let mut statement = self
            .db
            .prepare("SELECT device_id FROM pending_hellos ORDER BY created_at_ms")?;
        let devices = statement
            .query_map([], |row| row.get::<_, Vec<u8>>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut pending = Vec::new();
        for device in devices {
            let Ok(bytes) = <[u8; 32]>::try_from(device.as_slice()) else {
                continue;
            };
            let Ok(device) = EndpointId::from_bytes(&bytes) else {
                continue;
            };
            pending.extend(self.pending_hello(&device)?);
        }
        Ok(pending)
    }

    /// Drops the Hellos to every device of `user` (one answered, or the user gave up).
    pub fn delete_pending_hellos_to(&self, user: &UserKey) -> Result<()> {
        for pending in self.pending_hellos(0)? {
            if pending.target.user_key() == *user {
                self.delete_pending_hello(&pending.target.device_id())?;
            }
        }
        Ok(())
    }

    // ── contact requests ────────────────────────────────────────────────────

    /// Records a request; a newer one from the same user replaces it.
    pub fn save_contact_request(&self, request: &ContactRequestRow) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO contact_requests
             (user_key, device_id, profile, introducer, session, received_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                request.profile.user_key().as_slice(),
                request.device_id.as_bytes().as_slice(),
                wire::encode(&request.profile),
                request.introducer.as_slice(),
                request.session,
                request.received_at_ms as i64
            ],
        )?;
        Ok(())
    }

    /// Every request, oldest first.
    pub fn contact_requests(&self) -> Result<Vec<ContactRequestRow>> {
        let mut statement = self.db.prepare(
            "SELECT device_id, profile, introducer, session, received_at_ms FROM contact_requests
             ORDER BY received_at_ms",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut requests = Vec::new();
        for (device, profile, introducer, session, received_at_ms) in rows {
            let (Ok(device), Ok(introducer)) = (
                <[u8; 32]>::try_from(device.as_slice()),
                UserKey::try_from(introducer.as_slice()),
            ) else {
                continue;
            };
            let (Ok(device_id), Ok(profile)) = (
                EndpointId::from_bytes(&device),
                wire::decode::<Profile>(&profile),
            ) else {
                continue;
            };
            requests.push(ContactRequestRow {
                profile,
                device_id,
                introducer,
                session,
                received_at_ms: received_at_ms as u64,
            });
        }
        Ok(requests)
    }

    pub fn contact_request(&self, user: &UserKey) -> Result<Option<ContactRequestRow>> {
        Ok(self
            .contact_requests()?
            .into_iter()
            .find(|request| request.profile.user_key() == *user))
    }

    /// Whether a request from `user` was there.
    pub fn delete_contact_request(&self, user: &UserKey) -> Result<bool> {
        Ok(self.db.execute(
            "DELETE FROM contact_requests WHERE user_key = ?1",
            params![user.as_slice()],
        )? > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::group::tests::TestUser;

    fn target(user: &TestUser) -> HelloTarget {
        HelloTarget {
            display_name: "alice".into(),
            device_cert: user.profile.devices.entries[0].cert.clone(),
            inbox_key: [5; 32],
            introduced: false,
        }
    }

    #[test]
    fn invites_stay_valid_until_purged() {
        let store = Store::open_in_memory().unwrap();
        store.add_invite(&[1; 16], 5).unwrap();
        assert_eq!(store.invite_created_at(&[1; 16]).unwrap(), Some(5));
        assert_eq!(store.invite_created_at(&[1; 16]).unwrap(), Some(5));
        assert_eq!(store.invite_secrets(5).unwrap(), vec![[1; 16]]);
        assert!(store.invite_secrets(6).unwrap().is_empty());
        store.purge_invites(6).unwrap();
        assert_eq!(store.invite_created_at(&[1; 16]).unwrap(), None);
    }

    #[test]
    fn pending_hellos_roundtrip_and_expire() {
        let store = Store::open_in_memory().unwrap();
        let alice = TestUser::new("alice");
        let target = target(&alice);
        let device = target.device_id();
        store.save_pending_hello(&target, "pickle-1", 10).unwrap();
        store
            .update_pending_hello_session(&device, "pickle-2")
            .unwrap();
        assert!(!store.pending_hello(&device).unwrap().unwrap().posted);
        store.mark_hello_posted(&device).unwrap();
        let pending = store.pending_hello(&device).unwrap().unwrap();
        assert_eq!(
            (pending.target, pending.session.as_str(), pending.posted),
            (target, "pickle-2", true)
        );
        assert_eq!(store.pending_hellos(10).unwrap().len(), 1);
        assert!(store.pending_hellos(11).unwrap().is_empty());
        assert!(store.pending_hello(&device).unwrap().is_none());
    }

    #[test]
    fn hellos_to_a_user_are_dropped_together() {
        let store = Store::open_in_memory().unwrap();
        let alice = TestUser::new("alice");
        store.save_pending_hello(&target(&alice), "s", 10).unwrap();
        store.delete_pending_hellos_to(&alice.key()).unwrap();
        assert!(store.pending_hellos(0).unwrap().is_empty());
    }

    #[test]
    fn contact_requests_roundtrip() {
        let store = Store::open_in_memory().unwrap();
        let carol = TestUser::new("Carol");
        let request = ContactRequestRow {
            profile: carol.profile.clone(),
            device_id: carol.profile.devices.entries[0].device_id(),
            introducer: [7; 32],
            session: "pickle".into(),
            received_at_ms: 3,
        };
        store.save_contact_request(&request).unwrap();
        let stored = store.contact_request(&carol.key()).unwrap().unwrap();
        assert_eq!(
            (stored.profile, stored.introducer, stored.session.as_str()),
            (carol.profile.clone(), [7; 32], "pickle")
        );
        assert!(store.delete_contact_request(&carol.key()).unwrap());
        assert!(!store.delete_contact_request(&carol.key()).unwrap());
    }
}
