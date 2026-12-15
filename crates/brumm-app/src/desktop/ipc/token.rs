//! The profile's IPC secret: 32 random bytes in `ipc-token`, renewed by every daemon start.
//! It sits next to the database and is only readable by the owner (0600 on Unix; the profile
//! dir's ACL on Windows), so knowing it means having access to the profile anyway.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub const TOKEN_BYTES: usize = 32;
pub type Token = [u8; TOKEN_BYTES];

const TOKEN_FILE: &str = "ipc-token";
const TEMP_FILE: &str = "ipc-token.tmp";

fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(TOKEN_FILE)
}

/// A fresh token, written before the daemon listens (rename: a reader never sees half of it).
pub fn renew(data_dir: &Path) -> io::Result<Token> {
    let token: Token = rand::random();
    let target = path(data_dir);
    let temp = data_dir.join(TEMP_FILE);
    let _ = fs::remove_file(&temp);
    write_private(&temp, &token)?;
    fs::rename(&temp, &target)?;
    Ok(token)
}

pub fn read(data_dir: &Path) -> io::Result<Token> {
    let bytes = fs::read(path(data_dir))?;
    bytes
        .try_into()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "malformed ipc token"))
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    const OWNER_READ_WRITE: u32 = 0o600;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(OWNER_READ_WRITE)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    fs::write(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renewed_token_reads_back_and_changes() {
        let dir = std::env::temp_dir().join(format!("brumm-token-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let first = renew(&dir).unwrap();
        assert_eq!(read(&dir).unwrap(), first);
        let second = renew(&dir).unwrap();
        assert_ne!(first, second);
        assert_eq!(read(&dir).unwrap(), second);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(path(&dir)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
