//! Invites in both directions (SPEC.md §5.1). `invites`: our own invite secrets; each works for
//! anyone until it expires. `pending_hellos` (schema v21): invites we accepted whose inviter has
//! not answered yet, with the outbound Olm session (pickled, never plaintext). The Hello may have
//! gone to the inviter's mailbox, so the answer can take days and must survive restarts.

use anyhow::Result;
use iroh::EndpointId;
use rusqlite::{OptionalExtension, params};

use super::Store;
use crate::{invite::Invite, wire};

pub(super) const INVITES_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS invites (
    secret        BLOB PRIMARY KEY,
    created_at_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS pending_hellos (
    device_id     BLOB PRIMARY KEY,
    invite        BLOB NOT NULL,
    session       TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    posted        INTEGER NOT NULL DEFAULT 0
);
";

/// An invite we accepted, waiting for the inviter's answer.
#[derive(Debug, Clone)]
pub struct PendingHello {
    pub invite: Invite,
    /// The pickled outbound session the answer opens.
    pub session: String,
    pub created_at_ms: u64,
    /// The Hello went to the inviter's mailbox (it was unreachable).
    pub posted: bool,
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

    /// Records an accepted invite; a newer one for the same device replaces it.
    pub fn save_pending_hello(
        &self,
        invite: &Invite,
        session: &str,
        created_at_ms: u64,
    ) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO pending_hellos (device_id, invite, session, created_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                invite.device_addr.id.as_bytes().as_slice(),
                wire::encode(invite),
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
                "SELECT invite, session, created_at_ms, posted FROM pending_hellos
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
        row.map(|(invite, session, created_at_ms, posted)| {
            Ok(PendingHello {
                invite: wire::decode(&invite)?,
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

    /// Every pending accept, oldest first; those created before `before_ms` are dropped first.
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
}

#[cfg(test)]
mod tests {
    use iroh::EndpointAddr;

    use super::*;
    use crate::{identity::UserIdentity, mailbox};

    fn invite() -> Invite {
        let identity = UserIdentity::generate();
        let device = iroh::SecretKey::generate().public();
        Invite::new(
            "alice".into(),
            identity.certify_device(device, [3; 32], 1),
            EndpointAddr::from(device),
            [9; 16],
            [8; 32],
            mailbox::address(&[6; 32], mailbox::default_relays()),
        )
    }

    #[test]
    fn invites_stay_valid_until_purged() {
        let store = Store::open_in_memory().unwrap();
        store.add_invite(&[1; 16], 5).unwrap();
        assert_eq!(store.invite_created_at(&[1; 16]).unwrap(), Some(5));
        assert_eq!(store.invite_created_at(&[1; 16]).unwrap(), Some(5));
        store.purge_invites(6).unwrap();
        assert_eq!(store.invite_created_at(&[1; 16]).unwrap(), None);
    }

    #[test]
    fn pending_hellos_roundtrip_and_expire() {
        let store = Store::open_in_memory().unwrap();
        let invite = invite();
        let device = invite.device_addr.id;
        store.save_pending_hello(&invite, "pickle-1", 10).unwrap();
        store
            .update_pending_hello_session(&device, "pickle-2")
            .unwrap();
        assert!(!store.pending_hello(&device).unwrap().unwrap().posted);
        store.mark_hello_posted(&device).unwrap();
        let pending = store.pending_hello(&device).unwrap().unwrap();
        assert_eq!(
            (pending.invite, pending.session.as_str(), pending.posted),
            (invite, "pickle-2", true)
        );
        assert_eq!(store.pending_hellos(10).unwrap().len(), 1);
        assert!(store.pending_hellos(11).unwrap().is_empty());
        assert!(store.pending_hello(&device).unwrap().is_none());
    }
}
