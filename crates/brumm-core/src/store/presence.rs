//! Last sign of life per own device (schema v16, `device_seen`): when this device last heard from
//! it, directly or through a mailbox letter it posted. Shown as "last seen" in the device list.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::params;

use super::Store;
use crate::api::DeviceId;

/// Newer sightings within this step of the stored one are not written, so a burst of acks
/// costs no writes and the device list is not re-sent for each of them.
const SEEN_RESOLUTION_MS: u64 = 60 * 1000;

impl Store {
    /// Records a sighting. Returns whether the stored time moved (by at least
    /// [`SEEN_RESOLUTION_MS`], or it is the first one).
    pub fn note_device_seen(&self, device: &DeviceId, seen_at_ms: u64) -> Result<bool> {
        let changed = self.db.execute(
            "INSERT INTO device_seen (device_id, seen_at_ms) VALUES (?1, ?2)
             ON CONFLICT (device_id) DO UPDATE SET seen_at_ms = excluded.seen_at_ms
             WHERE excluded.seen_at_ms >= device_seen.seen_at_ms + ?3",
            params![
                device.as_slice(),
                seen_at_ms as i64,
                SEEN_RESOLUTION_MS as i64
            ],
        )?;
        Ok(changed > 0)
    }

    pub fn devices_seen(&self) -> Result<HashMap<DeviceId, u64>> {
        let mut statement = self
            .db
            .prepare("SELECT device_id, seen_at_ms FROM device_seen")?;
        let rows = statement.query_map([], |row| {
            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut seen = HashMap::new();
        for row in rows {
            let (device, at_ms) = row?;
            if let Ok(device) = DeviceId::try_from(device) {
                seen.insert(device, at_ms as u64);
            }
        }
        Ok(seen)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_step_forward_moves_the_sighting() {
        let store = Store::open_in_memory().unwrap();
        let device = [7; 32];
        let first = 1_000_000;
        assert!(store.note_device_seen(&device, first).unwrap());
        assert!(!store.note_device_seen(&device, first + 1).unwrap());
        assert!(
            !store
                .note_device_seen(&device, first - SEEN_RESOLUTION_MS)
                .unwrap()
        );
        let later = first + SEEN_RESOLUTION_MS;
        assert!(store.note_device_seen(&device, later).unwrap());
        assert_eq!(store.devices_seen().unwrap().get(&device), Some(&later));
    }
}
