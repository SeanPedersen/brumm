//! Durable registration state and admission control for APNs requests.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

const DEDUP_SECONDS: i64 = 24 * 60 * 60;
const LIMIT_WINDOW_SECONDS: i64 = 60;
const ALERTS_PER_MINUTE: i64 = 10;

pub struct Registrations(Connection);

impl Registrations {
    pub fn open(path: &str) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS registration (
                inbox TEXT PRIMARY KEY, token TEXT, allowed TEXT NOT NULL, issued INTEGER NOT NULL
            );
            CREATE TABLE IF NOT EXISTS delivery (
                inbox TEXT NOT NULL, id TEXT NOT NULL, created INTEGER NOT NULL,
                PRIMARY KEY (inbox, id)
            );
            CREATE INDEX IF NOT EXISTS delivery_age ON delivery(created);",
        )?;
        Ok(Self(db))
    }

    pub fn register(
        &self,
        inbox: &str,
        token: Option<&str>,
        allowed: &[String],
        issued: i64,
    ) -> Result<()> {
        self.0.execute(
            "INSERT INTO registration(inbox, token, allowed, issued) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(inbox) DO UPDATE SET token=excluded.token, allowed=excluded.allowed,
                issued=excluded.issued WHERE excluded.issued > registration.issued",
            params![inbox, token, serde_json::to_string(allowed)?, issued],
        )?;
        Ok(())
    }

    pub fn reserve(
        &mut self,
        inbox: &str,
        sender: &str,
        delivery: &str,
        now: i64,
    ) -> Result<Option<String>> {
        let transaction = self.0.transaction()?;
        let registration: Option<(String, String)> = transaction
            .query_row(
                "SELECT token, allowed FROM registration WHERE inbox=?1 AND token IS NOT NULL",
                [inbox],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((token, allowed)) = registration else {
            return Ok(None);
        };
        let allowed: Vec<String> = serde_json::from_str(&allowed)?;
        if !allowed.iter().any(|key| key == sender) {
            return Ok(None);
        }

        transaction.execute(
            "DELETE FROM delivery WHERE created < ?1",
            [now.saturating_sub(DEDUP_SECONDS)],
        )?;
        let count: i64 = transaction.query_row(
            "SELECT COUNT(*) FROM delivery WHERE inbox=?1 AND created >= ?2",
            params![inbox, now.saturating_sub(LIMIT_WINDOW_SECONDS)],
            |row| row.get(0),
        )?;
        if count >= ALERTS_PER_MINUTE {
            return Ok(None);
        }
        let inserted = transaction.execute(
            "INSERT OR IGNORE INTO delivery(inbox, id, created) VALUES (?1, ?2, ?3)",
            params![inbox, delivery, now],
        )?;
        transaction.commit()?;
        Ok((inserted != 0).then_some(token))
    }

    pub fn deactivate_if_current(&self, inbox: &str, token: &str) -> Result<()> {
        self.0.execute(
            "UPDATE registration SET token=NULL WHERE inbox=?1 AND token=?2",
            params![inbox, token],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_allowed_senders_can_reserve_an_alert_once() -> Result<()> {
        let mut registrations = Registrations::open(":memory:")?;
        registrations.register("inbox", Some("token"), &["allowed".into()], 100)?;
        assert_eq!(
            registrations.reserve("inbox", "unknown", "message", 100)?,
            None
        );
        assert_eq!(
            registrations
                .reserve("inbox", "allowed", "message", 100)?
                .as_deref(),
            Some("token")
        );
        assert_eq!(
            registrations.reserve("inbox", "allowed", "message", 101)?,
            None
        );
        Ok(())
    }

    #[test]
    fn stale_registration_and_old_apns_response_cannot_restore_or_clear_a_token() -> Result<()> {
        let mut registrations = Registrations::open(":memory:")?;
        let allowed = ["allowed".into()];
        registrations.register("inbox", Some("old"), &allowed, 100)?;
        registrations.register("inbox", Some("new"), &allowed, 101)?;
        registrations.deactivate_if_current("inbox", "old")?;
        assert_eq!(
            registrations
                .reserve("inbox", "allowed", "first", 101)?
                .as_deref(),
            Some("new")
        );
        registrations.register("inbox", None, &[], 102)?;
        registrations.register("inbox", Some("old"), &allowed, 100)?;
        assert_eq!(
            registrations.reserve("inbox", "allowed", "second", 103)?,
            None
        );
        Ok(())
    }
}
