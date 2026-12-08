//! One-shot private pipes. The listener uses the control-channel DACL and
//! authenticates the peer's user before returning its stream.
use crate::control;
use std::{
    hash::{BuildHasher, RandomState},
    io,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

static NEXT: AtomicU64 = AtomicU64::new(0);

pub type PrivateStream = control::Stream;

/// A bound local pipe with a random name and a user-only DACL.
pub struct PrivatePipe {
    name: String,
    listener: control::Listener,
    // Accepted streams survive a caller cancelling a pending first-byte read.
    pending: tokio::sync::Mutex<Option<PrivateStream>>,
}

impl PrivatePipe {
    /// Bind `\\.\pipe\latte-work-<tag>-<unique>`. `tag` is ASCII alphanumeric or `-`.
    pub fn bind(tag: &str) -> io::Result<Self> {
        if tag.is_empty()
            || tag.len() > 32
            || !tag
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "pipe tag must be lowercase ASCII alphanumeric or '-'",
            ));
        }
        // RandomState keys its hashes from system entropy. Use both halves in the name.
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let key = RandomState::new();
        let high = key.hash_one((sequence, 0u8));
        let low = key.hash_one((sequence, 1u8));
        let name = format!(r"\\.\pipe\latte-work-{tag}-{high:016x}{low:016x}");
        let listener = control::listen(&name)?;
        Ok(Self {
            name,
            listener,
            pending: tokio::sync::Mutex::new(None),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Accept one authenticated client. The stream is returned only after the
    /// kernel-reported peer token matches the current user.
    pub async fn accept_once(&self) -> io::Result<PrivateStream> {
        authenticate(self.listener.accept().await?)
    }

    /// Node/libuv clients need one read before Windows permits impersonation.
    /// Only one bounded byte is buffered before authentication; the caller must
    /// put it back into its frame buffer before decoding any application input.
    pub async fn accept_with_prefix(&self) -> io::Result<(PrivateStream, u8)> {
        use tokio::io::AsyncReadExt;
        let mut pending = self.pending.lock().await;
        if pending.is_none() {
            *pending = Some(self.listener.accept().await?);
        }
        let mut prefix = [0];
        let read = tokio::time::timeout(
            Duration::from_secs(5),
            pending
                .as_mut()
                .expect("accepted private stream")
                .read_exact(&mut prefix),
        )
        .await
        .unwrap_or_else(|_| {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "private pipe handshake timed out",
            ))
        });
        // External cancellation before this point leaves the stream for the next call.
        let stream = pending.take().expect("accepted private stream");
        if let Err(error) = read {
            stream.evade_limbo();
            return Err(error);
        }
        Ok((authenticate(stream)?, prefix[0]))
    }
}

fn authenticate(stream: PrivateStream) -> io::Result<PrivateStream> {
    if let Err(error) = control::verify_peer(&stream) {
        stream.evade_limbo();
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, error));
    }
    Ok(stream)
}

/// Synchronous connect for helper processes that run before the async runtime.
pub fn connect_file_once(name: &str) -> io::Result<std::fs::File> {
    control::connect_file_once(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn accept_once_rejects_closed_peer_then_accepts_next_client() {
        tokio::time::timeout(Duration::from_secs(10), async {
            let pipe = PrivatePipe::bind("accept-once").unwrap();
            drop(connect_file_once(pipe.name()).unwrap());
            let error = pipe.accept_once().await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
            let _client = connect_file_once(pipe.name()).unwrap();
            pipe.accept_once().await.unwrap().evade_limbo();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn prefix_accept_recovers_from_eof_and_handshake_timeout() {
        use std::io::Write;
        tokio::time::timeout(Duration::from_secs(15), async {
            let pipe = PrivatePipe::bind("prefix-recovery").unwrap();
            drop(connect_file_once(pipe.name()).unwrap());
            assert!(pipe.accept_with_prefix().await.is_err());
            let mut closed = connect_file_once(pipe.name()).unwrap();
            closed.write_all(b"x").unwrap();
            drop(closed);
            let error = pipe.accept_with_prefix().await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            let idle = connect_file_once(pipe.name()).unwrap();
            let error = pipe.accept_with_prefix().await.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            let mut client = connect_file_once(pipe.name()).unwrap();
            client.write_all(b"x").unwrap();
            let (stream, prefix) = pipe.accept_with_prefix().await.unwrap();
            assert_eq!(prefix, b'x');
            stream.evade_limbo();
            drop(idle);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn cancelling_prefix_accept_preserves_the_connected_client() {
        use std::io::Write;
        tokio::time::timeout(Duration::from_secs(10), async {
            let pipe = PrivatePipe::bind("prefix-cancel").unwrap();
            let mut client = connect_file_once(pipe.name()).unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(50), pipe.accept_with_prefix())
                    .await
                    .is_err()
            );
            client.write_all(b"y").unwrap();
            let (stream, prefix) = pipe.accept_with_prefix().await.unwrap();
            assert_eq!(prefix, b'y');
            stream.evade_limbo();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_flushed_pipe_closes_the_client_with_eof() {
        use std::sync::mpsc;
        let pipe = PrivatePipe::bind("roundtrip").unwrap();
        let name = pipe.name().to_owned();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut file = connect_file_once(&name).unwrap();
            let mut data = Vec::new();
            file.read_to_end(&mut data).unwrap();
            let _ = tx.send(data);
        });
        let mut stream = pipe.accept_once().await.unwrap();
        stream.write_all(b"secret").await.unwrap();
        stream.flush().await.unwrap();
        stream.evade_limbo();
        let data = tokio::task::spawn_blocking(move || {
            rx.recv_timeout(std::time::Duration::from_secs(10))
        })
        .await
        .unwrap()
        .expect("client did not see EOF");
        assert_eq!(data, b"secret");
    }
}
