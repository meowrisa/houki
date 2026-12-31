//! Platform IPC listeners: Unix domain sockets on Unix and named pipes on Windows.

use crate::rpc::Endpoint;
use std::io;

const SLOT_COUNT: u8 = 10;

#[cfg(unix)]
mod imp {
    use super::{Endpoint, SLOT_COUNT};
    use std::env;
    use std::fs;
    use std::io;
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    use std::path::PathBuf;
    use tokio::net::{UnixListener, UnixStream};

    pub type RpcStream = UnixStream;

    /// Removes the socket file on drop only if it still refers to the inode we bound.
    pub struct SocketGuard {
        path: PathBuf,
        dev: u64,
        ino: u64,
    }

    impl Drop for SocketGuard {
        fn drop(&mut self) {
            if let Ok(meta) = fs::symlink_metadata(&self.path)
                && meta.file_type().is_socket()
                && meta.dev() == self.dev
                && meta.ino() == self.ino
            {
                let _ = fs::remove_file(&self.path);
            }
        }
    }

    pub struct RpcListener {
        listener: UnixListener,
        address: String,
        guard: Option<SocketGuard>,
    }

    fn platform_dir() -> PathBuf {
        for var in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
            if let Some(val) = env::var_os(var)
                && !val.is_empty()
            {
                return PathBuf::from(val);
            }
        }
        PathBuf::from("/tmp")
    }

    impl RpcListener {
        pub async fn bind(endpoint: Endpoint) -> io::Result<Self> {
            let dir = match endpoint {
                Endpoint::Platform => platform_dir(),
                Endpoint::Directory(path) => path,
            };

            for slot in 0..SLOT_COUNT {
                let path = dir.join(format!("discord-ipc-{slot}"));
                match fs::symlink_metadata(&path) {
                    Ok(meta) => {
                        if !meta.file_type().is_socket() {
                            continue;
                        }
                        match UnixStream::connect(&path).await {
                            Ok(_live) => continue,
                            Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => {
                                let _ = fs::remove_file(&path);
                            }
                            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                            Err(_) => continue,
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err),
                }

                let listener = match UnixListener::bind(&path) {
                    Ok(listener) => listener,
                    Err(err) if err.kind() == io::ErrorKind::AddrInUse => continue,
                    Err(err) => return Err(err),
                };

                if let Err(err) = fs::set_permissions(&path, fs::Permissions::from_mode(0o600)) {
                    let _ = fs::remove_file(&path);
                    return Err(err);
                }

                let meta = fs::symlink_metadata(&path)?;
                let guard = SocketGuard {
                    path: path.clone(),
                    dev: meta.dev(),
                    ino: meta.ino(),
                };

                return Ok(Self {
                    listener,
                    address: path.to_string_lossy().into_owned(),
                    guard: Some(guard),
                });
            }

            Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "all discord-ipc slots are in use",
            ))
        }

        pub fn address(&self) -> &str {
            &self.address
        }

        pub fn take_guard(&mut self) -> Option<SocketGuard> {
            self.guard.take()
        }

        pub async fn accept(&mut self) -> io::Result<RpcStream> {
            let (stream, _) = self.listener.accept().await?;
            Ok(stream)
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::{Endpoint, SLOT_COUNT};
    use std::io;
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

    pub type RpcStream = NamedPipeServer;

    pub struct SocketGuard;

    pub struct RpcListener {
        address: String,
        pending: NamedPipeServer,
    }

    fn is_slot_taken(err: &io::Error) -> bool {
        matches!(err.raw_os_error(), Some(5 | 183 | 231))
            || matches!(
                err.kind(),
                io::ErrorKind::PermissionDenied
                    | io::ErrorKind::AddrInUse
                    | io::ErrorKind::AlreadyExists
            )
    }

    impl RpcListener {
        pub async fn bind(endpoint: Endpoint) -> io::Result<Self> {
            let prefix = match endpoint {
                Endpoint::Platform => r"\\?\pipe\discord-ipc".to_string(),
                Endpoint::PipePrefix(prefix) => prefix,
            };

            for slot in 0..SLOT_COUNT {
                let address = format!("{prefix}-{slot}");
                match ServerOptions::new()
                    .first_pipe_instance(true)
                    .reject_remote_clients(true)
                    .create(&address)
                {
                    Ok(pending) => return Ok(Self { address, pending }),
                    Err(err) if is_slot_taken(&err) => continue,
                    Err(err) => return Err(err),
                }
            }

            Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "all discord-ipc slots are in use",
            ))
        }

        pub fn address(&self) -> &str {
            &self.address
        }

        pub fn take_guard(&mut self) -> Option<SocketGuard> {
            Some(SocketGuard)
        }

        pub async fn accept(&mut self) -> io::Result<RpcStream> {
            let connected = self.pending.connect().await;
            // An instance whose client has already gone cannot be waited on again.
            let next = ServerOptions::new()
                .first_pipe_instance(false)
                .reject_remote_clients(true)
                .create(&self.address)?;
            let stream = std::mem::replace(&mut self.pending, next);
            connected.map(|()| stream)
        }
    }
}

pub use imp::{RpcListener, RpcStream, SocketGuard};

pub async fn bind(endpoint: Endpoint) -> io::Result<RpcListener> {
    RpcListener::bind(endpoint).await
}
