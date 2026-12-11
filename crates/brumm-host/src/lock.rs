//! One running core per profile directory (desktop app, CLI, daemon alike). Two processes on the same SQLite file would both
//! advance the same Olm ratchets and break the sessions for good. The lock is held for the whole
//! life of the core, including its shutdown drain, so a relaunch during the drain waits instead
//! of overlapping. The OS releases it when the process ends, however it ends.

use std::{
    fs::{self, File, TryLockError},
    path::Path,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use brumm_core::node::SHUTDOWN_DRAIN_MAX;

const LOCK_FILE: &str = "brumm.lock";
/// How often a waiting process retries the lock.
pub const POLL_INTERVAL: Duration = Duration::from_millis(100);
/// The previous process may still be draining; after this it counts as a live second instance.
const MAX_WAIT: Duration = Duration::from_secs(SHUTDOWN_DRAIN_MAX.as_secs() + 5);

/// Holds the exclusive lock until dropped.
pub struct ProfileLock {
    _file: File,
}

impl ProfileLock {
    /// Waits up to `MAX_WAIT` for a previous process to finish its drain, then fails.
    pub fn acquire(data_dir: &Path) -> Result<Self> {
        let started = Instant::now();
        loop {
            if let Some(lock) = Self::try_acquire(data_dir)? {
                return Ok(lock);
            }
            if started.elapsed() >= MAX_WAIT {
                bail!("another brumm instance is already using this profile");
            }
            thread::sleep(POLL_INTERVAL);
        }
    }

    /// Takes the lock if it is free; `None` while another process holds it.
    pub fn try_acquire(data_dir: &Path) -> Result<Option<Self>> {
        fs::create_dir_all(data_dir).context("create data dir")?;
        let file = File::create(data_dir.join(LOCK_FILE)).context("open lock file")?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => Err(err).context("lock profile"),
        }
    }
}
