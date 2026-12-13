//! Chats pinned to the top of the sidebar (schema v20). Local to this device: pins are never
//! sent to a contact or synced to our other devices.

use std::collections::HashSet;

use anyhow::Result;
use rusqlite::params;

use super::Store;
use crate::conversation::ConversationId;

pub(super) const PINNED_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS pinned (
    conversation BLOB PRIMARY KEY
);
";

impl Store {
    /// Pins or unpins a chat. Both are idempotent.
    pub fn set_pinned(&self, conversation: &ConversationId, pinned: bool) -> Result<()> {
        let key = conversation.to_stored();
        if pinned {
            self.db.execute(
                "INSERT OR IGNORE INTO pinned (conversation) VALUES (?1)",
                params![key.as_slice()],
            )?;
        } else {
            self.db.execute(
                "DELETE FROM pinned WHERE conversation = ?1",
                params![key.as_slice()],
            )?;
        }
        Ok(())
    }

    /// Every pinned chat. A corrupt key is ignored.
    pub fn pinned_set(&self) -> Result<HashSet<ConversationId>> {
        let mut statement = self.db.prepare("SELECT conversation FROM pinned")?;
        let rows = statement.query_map([], |row| row.get::<_, Vec<u8>>(0))?;
        let mut pinned = HashSet::new();
        for bytes in rows {
            if let Some(conversation) = ConversationId::from_stored(&bytes?) {
                pinned.insert(conversation);
            }
        }
        Ok(pinned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(byte: u8) -> ConversationId {
        ConversationId::Direct([byte; 32])
    }

    #[test]
    fn pin_and_unpin_roundtrip() {
        let store = Store::open_in_memory().unwrap();
        let (a, b) = (chat(1), ConversationId::Group([2; 32]));
        assert!(store.pinned_set().unwrap().is_empty());
        store.set_pinned(&a, true).unwrap();
        store.set_pinned(&a, true).unwrap();
        store.set_pinned(&b, true).unwrap();
        assert_eq!(store.pinned_set().unwrap(), HashSet::from([a, b]));
        store.set_pinned(&a, false).unwrap();
        assert_eq!(store.pinned_set().unwrap(), HashSet::from([b]));
    }

    #[test]
    fn pins_survive_reopen() {
        let dir = std::env::temp_dir().join(format!("brumm-pin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("brumm.db");
        let a = chat(3);
        Store::open(&path).unwrap().set_pinned(&a, true).unwrap();
        assert_eq!(
            Store::open(&path).unwrap().pinned_set().unwrap(),
            HashSet::from([a])
        );
        std::fs::remove_dir_all(&dir).ok();
    }
}
