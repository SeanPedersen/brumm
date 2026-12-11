//! "Last seen" of our other devices: every sign of life (an ack, a direct frame, a mailbox letter
//! it posted) is stored, and the device list goes out again when a time moved.

use anyhow::Result;
use iroh::EndpointId;

use super::Node;
use crate::clock::now_ms;

const MS_PER_SEC: u64 = 1000;

impl Node {
    /// Our other device was alive at `at_ms` (capped at now: a skewed clock must not show
    /// a sighting in the future). Anything that is not an own device is ignored.
    pub(super) fn own_device_seen(&mut self, device: &EndpointId, at_ms: u64) -> Result<()> {
        if self.own_other_device(device).is_none() {
            return Ok(());
        }
        if self
            .store
            .note_device_seen(device.as_bytes(), at_ms.min(now_ms()))?
        {
            self.emit_devices();
        }
        Ok(())
    }

    /// Our other device posted a letter at `posted_at_secs` (the relay event's creation time).
    pub(super) fn own_device_posted(
        &mut self,
        device: &EndpointId,
        posted_at_secs: u64,
    ) -> Result<()> {
        self.own_device_seen(device, posted_at_secs.saturating_mul(MS_PER_SEC))
    }
}
