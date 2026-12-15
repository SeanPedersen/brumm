//! Where the daemon listens: a Unix socket `brumm.sock` in the profile dir, or on Windows a
//! named pipe named after the profile dir. Only the daemon holding the profile's daemon lock
//! binds it, so removing a stale socket file is safe.

use std::{io, path::Path};

use tokio::io::{AsyncRead, AsyncWrite};

/// A connected stream, either side.
pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> Stream for T {}

pub type BoxedStream = Box<dyn Stream>;

#[cfg(unix)]
pub use unix::{Listener, connect};
#[cfg(windows)]
pub use windows::{Listener, connect};

#[cfg(unix)]
mod unix {
    use std::path::PathBuf;

    use tokio::net::{UnixListener, UnixStream};

    use super::*;

    const SOCKET_FILE: &str = "brumm.sock";

    fn socket_path(data_dir: &Path) -> PathBuf {
        data_dir.join(SOCKET_FILE)
    }

    pub struct Listener {
        listener: UnixListener,
        path: PathBuf,
    }

    impl Listener {
        /// Call only while holding the daemon lock.
        pub fn bind(data_dir: &Path) -> io::Result<Self> {
            use std::os::unix::fs::PermissionsExt;
            const OWNER_READ_WRITE: u32 = 0o600;
            let path = socket_path(data_dir);
            match std::fs::remove_file(&path) {
                Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
                _ => {}
            }
            let listener = UnixListener::bind(&path)?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(OWNER_READ_WRITE))?;
            Ok(Self { listener, path })
        }

        pub async fn accept(&mut self) -> io::Result<BoxedStream> {
            let (stream, _) = self.listener.accept().await?;
            Ok(Box::new(stream))
        }
    }

    impl Drop for Listener {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    pub async fn connect(data_dir: &Path) -> io::Result<BoxedStream> {
        Ok(Box::new(UnixStream::connect(socket_path(data_dir)).await?))
    }
}

#[cfg(windows)]
mod windows {
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer, ServerOptions};

    use super::*;

    /// Unique per profile dir: a pipe name is machine-wide, not per user.
    fn pipe_name(data_dir: &Path) -> String {
        let digest = blake3::hash(data_dir.as_os_str().as_encoded_bytes());
        format!(r"\\.\pipe\brumm-{}", &digest.to_hex()[..32])
    }

    pub struct Listener {
        name: String,
        next: NamedPipeServer,
    }

    impl Listener {
        /// `first_pipe_instance`: fails if anyone else already owns the name.
        pub fn bind(data_dir: &Path) -> io::Result<Self> {
            let name = pipe_name(data_dir);
            let next = ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .create(&name)?;
            Ok(Self { name, next })
        }

        pub async fn accept(&mut self) -> io::Result<BoxedStream> {
            self.next.connect().await?;
            let fresh = ServerOptions::new()
                .reject_remote_clients(true)
                .create(&self.name)?;
            let connected = std::mem::replace(&mut self.next, fresh);
            Ok(Box::new(connected))
        }
    }

    pub async fn connect(data_dir: &Path) -> io::Result<BoxedStream> {
        Ok(Box::new(ClientOptions::new().open(pipe_name(data_dir))?))
    }
}
