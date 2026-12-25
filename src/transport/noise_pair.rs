//! Shared length bounds and authenticated Noise pairing for ordered byte streams.
use std::collections::VecDeque;
use std::io::{Error, ErrorKind};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use super::noise::handshake_stream;
use super::websocket_noise_state::{Identity, ServerPin, StateStore};
use anyhow::{anyhow, bail, Context as _, Result};
use snowstorm::{Builder, NoiseStream, SnowstormError};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

const XX_PATTERN: &str = "Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s";
pub(crate) const IK_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
const XX_FIRST_MESSAGE_LEN: usize = 48;
const IK_FIRST_MESSAGE_LEN: usize = 96;
pub(crate) const MAX_PRE_APPLICATION_MESSAGE_LEN: usize = 4 * 1024;
pub(crate) const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const PAIR_READY: &[u8] = b"pair-ready-v1";
const PAIR_COMMIT: &[u8] = b"pair-commit-v1";
const PAIR_DONE: &[u8] = b"pair-done-v1";

#[derive(Debug)]
pub struct PrefixedStream<T> {
    prefix: VecDeque<u8>,
    inner: T,
}

impl<T> PrefixedStream<T> {
    fn new(inner: T, prefix: impl IntoIterator<Item = u8>) -> Self {
        Self {
            prefix: prefix.into_iter().collect(),
            inner,
        }
    }

    pub(crate) fn get_inner(&self) -> &T {
        &self.inner
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for PrefixedStream<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        if !self.prefix.is_empty() && buf.remaining() > 0 {
            let count = self.prefix.len().min(buf.remaining());
            let bytes: Vec<u8> = self.prefix.drain(..count).collect();
            buf.put_slice(&bytes);
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for PrefixedStream<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[derive(Debug)]
pub struct HandshakeGuard<T> {
    inner: T,
    enabled: bool,
    length_bytes: [u8; 2],
    length_bytes_read: usize,
    message_bytes_remaining: usize,
}

impl<T> HandshakeGuard<T> {
    pub(crate) fn new(inner: T) -> Self {
        Self {
            inner,
            enabled: true,
            length_bytes: [0; 2],
            length_bytes_read: 0,
            message_bytes_remaining: 0,
        }
    }

    pub(crate) fn disable(&mut self) {
        self.enabled = false;
    }

    pub(crate) fn get_inner(&self) -> &T {
        &self.inner
    }

    fn inspect(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        if !self.enabled {
            return Ok(());
        }
        for byte in bytes {
            if self.message_bytes_remaining > 0 {
                self.message_bytes_remaining -= 1;
                continue;
            }
            self.length_bytes[self.length_bytes_read] = *byte;
            self.length_bytes_read += 1;
            if self.length_bytes_read == 2 {
                let len = u16::from_le_bytes(self.length_bytes) as usize;
                self.length_bytes_read = 0;
                if len > MAX_PRE_APPLICATION_MESSAGE_LEN {
                    return Err(Error::new(
                        ErrorKind::InvalidData,
                        "pre-application message exceeds limit",
                    ));
                }
                self.message_bytes_remaining = len;
            }
        }
        Ok(())
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for HandshakeGuard<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        match Pin::new(&mut self.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                let received = buf.filled()[before..].to_vec();
                Poll::Ready(self.inspect(&received))
            }
            other => other,
        }
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for HandshakeGuard<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub type Paired<T> = NoiseStream<HandshakeGuard<PrefixedStream<T>>>;

pub(crate) struct Pairing {
    pub state: Arc<StateStore>,
    pub identity: Identity,
    pub bootstrap_psk: [u8; 32],
    // P2P also pins the initiator. Legacy servers retain their client registry.
    pub peer_to_peer: bool,
}

impl Pairing {
    fn builder(&self, pattern: &str) -> Result<Builder<'_>> {
        let builder = Builder::new(pattern.parse()?).local_private_key(&self.identity.private_key);
        Ok(if self.peer_to_peer {
            builder.prologue(b"rathole/p2p/relay/v1")
        } else {
            builder
        })
    }

    pub async fn initiate<T: AsyncRead + AsyncWrite + Unpin>(
        &self,
        io: T,
        pin: Option<ServerPin>,
    ) -> Result<Paired<T>> {
        let guarded = HandshakeGuard::new(PrefixedStream::new(io, []));
        match pin {
            Some(pin) => {
                let state = self
                    .builder(IK_PATTERN)?
                    .remote_public_key(&pin.public_key)
                    .build_initiator()?;
                let mut stream = handshake_stream(guarded, state, |_| Ok(()))
                    .await
                    .with_context(|| "Noise IK handshake failed")?;
                stream.get_inner_mut().disable();
                Ok(stream)
            }
            None => {
                let state = self
                    .builder(XX_PATTERN)?
                    .psk(3, &self.bootstrap_psk)
                    .build_initiator()?;
                let mut server_public_key = None;
                let mut stream = handshake_stream(guarded, state, |key| {
                    server_public_key = Some(key.to_vec());
                    Ok(())
                })
                .await
                .with_context(|| "Noise pairing handshake failed")?;
                Self::expect_marker(&mut stream, PAIR_READY).await?;
                let server_public_key = server_public_key
                    .ok_or_else(|| anyhow!("pairing did not authenticate the server identity"))?;
                self.state.save_client_pin(&server_public_key)?;
                Self::send_marker(&mut stream, PAIR_COMMIT).await?;
                Self::expect_marker(&mut stream, PAIR_DONE).await?;
                stream.get_inner_mut().disable();
                Ok(stream)
            }
        }
    }

    pub async fn respond<T: AsyncRead + AsyncWrite + Unpin>(&self, mut io: T) -> Result<Paired<T>> {
        let mut prefix = [0u8; 2];
        io.read_exact(&mut prefix).await?;
        let first_len = u16::from_le_bytes(prefix) as usize;
        if first_len > MAX_PRE_APPLICATION_MESSAGE_LEN {
            bail!("invalid pre-application message");
        }
        let guarded = HandshakeGuard::new(PrefixedStream::new(io, prefix));
        match first_len {
            XX_FIRST_MESSAGE_LEN => {
                let state = self
                    .builder(XX_PATTERN)?
                    .psk(3, &self.bootstrap_psk)
                    .build_responder()?;
                let mut client_public_key = None;
                let mut stream = handshake_stream(guarded, state, |key| {
                    client_public_key = Some(key.to_vec());
                    Ok(())
                })
                .await
                .with_context(|| "Noise pairing handshake failed")?;
                let client_public_key = client_public_key
                    .ok_or_else(|| anyhow!("pairing did not authenticate the client identity"))?;
                if self.peer_to_peer {
                    self.state.save_client_pin(&client_public_key)?;
                } else {
                    self.state.register_client(&client_public_key)?;
                }
                Self::send_marker(&mut stream, PAIR_READY).await?;
                Self::expect_marker(&mut stream, PAIR_COMMIT).await?;
                Self::send_marker(&mut stream, PAIR_DONE).await?;
                stream.get_inner_mut().disable();
                Ok(stream)
            }
            IK_FIRST_MESSAGE_LEN => {
                let state_store = self.state.clone();
                let state = self.builder(IK_PATTERN)?.build_responder()?;
                let mut stream = handshake_stream(guarded, state, move |key| {
                    let authorized = if self.peer_to_peer {
                        state_store
                            .load_client_pin()
                            .map(|pin| pin.is_some_and(|p| p.public_key == key))
                    } else {
                        state_store.is_client_registered(key)
                    };
                    match authorized {
                        Ok(true) => Ok(()),
                        _ => Err(SnowstormError::HandshakeError(
                            "client authorization failed".to_string(),
                        )),
                    }
                })
                .await
                .with_context(|| "Noise IK handshake failed")?;
                stream.get_inner_mut().disable();
                Ok(stream)
            }
            _ => bail!("invalid pre-application handshake shape"),
        }
    }

    async fn send_marker<T: AsyncRead + AsyncWrite + Unpin>(
        stream: &mut T,
        marker: &[u8],
    ) -> Result<()> {
        stream.write_all(marker).await?;
        stream.flush().await?;
        Ok(())
    }

    async fn expect_marker<T: AsyncRead + AsyncWrite + Unpin>(
        stream: &mut T,
        marker: &[u8],
    ) -> Result<()> {
        let mut received = vec![0u8; marker.len()];
        stream.read_exact(&mut received).await?;
        if received != marker {
            bail!("invalid encrypted pairing confirmation");
        }
        Ok(())
    }
}
