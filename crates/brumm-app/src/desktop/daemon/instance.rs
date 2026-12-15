//! One daemon per profile. Separate from the `ProfileLock`: a quitting daemon gives this up
//! right away (so a new one can listen and tell the window it is waiting) but keeps the
//! profile lock until its outbox drain is over. The OS releases it however the process ends.

use std::{
    fs::{self, File, TryLockError},
    io,
    path::Path,
};

const LOCK_FILE: &str = "daemon.lock";

/// Held until dropped.
pub struct InstanceLock {
    _file: File,
}

impl InstanceLock {
    /// `None` while another daemon of this profile runs.
    pub fn try_acquire(data_dir: &Path) -> io::Result<Option<Self>> {
        fs::create_dir_all(data_dir)?;
        let file = File::create(data_dir.join(LOCK_FILE))?;
        match file.try_lock() {
            Ok(()) => Ok(Some(Self { _file: file })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(err)) => Err(err),
        }
    }
}
