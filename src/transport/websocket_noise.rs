use std::collections::VecDeque;
use std::fmt::{Debug, Formatter};
use std::io::{Error, ErrorKind};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use anyhow::{anyhow, bail, Context as _, Result};
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use snowstorm::{Builder, NoiseStream, SnowstormError};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream, ToSocketAddrs};
use tokio::sync::Mutex;
use tokio::time;

use super::noise::handshake_stream;
use super::websocket::WebsocketTunnel;
use super::websocket_noise_state::{Identity, ServerPin, StateStore};
use super::{AddrMaybeCached, SocketOpts, Transport, WebsocketTransport};
use crate::config::{TransportConfig, TransportRole};

const XX_PATTERN: &str = "Noise_XXpsk3_25519_ChaChaPoly_BLAKE2s";
const IK_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
const XX_FIRST_MESSAGE_LEN: usize = 48;
const IK_FIRST_MESSAGE_LEN: usize = 96;
const MAX_PRE_APPLICATION_MESSAGE_LEN: usize = 4 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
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

    fn get_inner(&self) -> &T {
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
    fn new(inner: T) -> Self {
        Self {
            inner,
            enabled: true,
            length_bytes: [0; 2],
            length_bytes_read: 0,
            message_bytes_remaining: 0,
        }
    }

    fn disable(&mut self) {
        self.enabled = false;
    }

    fn get_inner(&self) -> &T {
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

type GuardedWebsocket = HandshakeGuard<PrefixedStream<WebsocketTunnel>>;
pub type WebsocketNoiseStream = NoiseStream<GuardedWebsocket>;

impl HandshakeGuard<PrefixedStream<WebsocketTunnel>> {
    fn websocket(&self) -> &WebsocketTunnel {
        self.get_inner().get_inner()
    }
}

pub struct WebsocketNoiseTransport {
    websocket: WebsocketTransport,
    role: TransportRole,
    state: Arc<StateStore>,
    identity: Identity,
    bootstrap_psk: [u8; 32],
    pairing: Arc<Mutex<()>>,
}

impl Debug for WebsocketNoiseTransport {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebsocketNoiseTransport")
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

impl WebsocketNoiseTransport {
    fn derive_bootstrap_psk(token: &[u8]) -> [u8; 32] {
        let mut digest = Sha256::new();
        digest.update(b"websocket-noise/bootstrap-psk/v1\0");
        digest.update(token);
        digest.finalize().into()
    }

    async fn client_connect(
        &self,
        addr: &AddrMaybeCached,
        pin: Option<ServerPin>,
    ) -> Result<WebsocketNoiseStream> {
        let websocket = self.websocket.connect(addr).await?;
        let guarded = HandshakeGuard::new(PrefixedStream::new(websocket, []));
        match pin {
            Some(pin) => {
                let state = Builder::new(IK_PATTERN.parse()?)
                    .local_private_key(&self.identity.private_key)
                    .remote_public_key(&pin.public_key)
                    .build_initiator()?;
                let mut stream = handshake_stream(guarded, state, |_| Ok(()))
                    .await
                    .with_context(|| "websocket-noise IK handshake failed")?;
                stream.get_inner_mut().disable();
                Ok(stream)
            }
            None => {
                let state = Builder::new(XX_PATTERN.parse()?)
                    .local_private_key(&self.identity.private_key)
                    .psk(3, &self.bootstrap_psk)
                    .build_initiator()?;
                let mut server_public_key = None;
                let mut stream = handshake_stream(guarded, state, |key| {
                    server_public_key = Some(key.to_vec());
                    Ok(())
                })
                .await
                .with_context(|| "websocket-noise pairing handshake failed")?;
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

    async fn server_handshake(&self, raw: TcpStream) -> Result<WebsocketNoiseStream> {
        let mut websocket = self.websocket.handshake(raw).await?;
        let mut prefix = [0u8; 2];
        websocket.read_exact(&mut prefix).await?;
        let first_len = u16::from_le_bytes(prefix) as usize;
        if first_len > MAX_PRE_APPLICATION_MESSAGE_LEN {
            bail!("invalid pre-application message");
        }
        let guarded = HandshakeGuard::new(PrefixedStream::new(websocket, prefix));
        match first_len {
            XX_FIRST_MESSAGE_LEN => {
                let state = Builder::new(XX_PATTERN.parse()?)
                    .local_private_key(&self.identity.private_key)
                    .psk(3, &self.bootstrap_psk)
                    .build_responder()?;
                let mut client_public_key = None;
                let mut stream = handshake_stream(guarded, state, |key| {
                    client_public_key = Some(key.to_vec());
                    Ok(())
                })
                .await
                .with_context(|| "websocket-noise pairing handshake failed")?;
                let client_public_key = client_public_key
                    .ok_or_else(|| anyhow!("pairing did not authenticate the client identity"))?;
                self.state.register_client(&client_public_key)?;
                Self::send_marker(&mut stream, PAIR_READY).await?;
                Self::expect_marker(&mut stream, PAIR_COMMIT).await?;
                Self::send_marker(&mut stream, PAIR_DONE).await?;
                stream.get_inner_mut().disable();
                Ok(stream)
            }
            IK_FIRST_MESSAGE_LEN => {
                let state_store = self.state.clone();
                let state = Builder::new(IK_PATTERN.parse()?)
                    .local_private_key(&self.identity.private_key)
                    .build_responder()?;
                let mut stream = handshake_stream(guarded, state, move |key| {
                    match state_store.is_client_registered(key) {
                        Ok(true) => Ok(()),
                        _ => Err(SnowstormError::HandshakeError(
                            "client authorization failed".to_string(),
                        )),
                    }
                })
                .await
                .with_context(|| "websocket-noise IK handshake failed")?;
                stream.get_inner_mut().disable();
                Ok(stream)
            }
            _ => bail!("invalid pre-application handshake shape"),
        }
    }

    async fn send_marker(stream: &mut WebsocketNoiseStream, marker: &[u8]) -> Result<()> {
        stream.write_all(marker).await?;
        stream.flush().await?;
        Ok(())
    }

    async fn expect_marker(stream: &mut WebsocketNoiseStream, marker: &[u8]) -> Result<()> {
        let mut received = vec![0u8; marker.len()];
        stream.read_exact(&mut received).await?;
        if received != marker {
            bail!("invalid encrypted pairing confirmation");
        }
        Ok(())
    }
}

#[async_trait]
impl Transport for WebsocketNoiseTransport {
    type Acceptor = TcpListener;
    type RawStream = TcpStream;
    type Stream = WebsocketNoiseStream;

    fn new(config: &TransportConfig) -> Result<Self> {
        let runtime = config
            .runtime
            .as_ref()
            .ok_or_else(|| anyhow!("missing websocket-noise runtime configuration"))?;
        let state = Arc::new(StateStore::open(&runtime.state_dir)?);
        let identity = match runtime.role {
            TransportRole::Client => state.load_or_create_client_identity()?,
            TransportRole::Server => state.load_or_create_server_identity()?,
        };
        Ok(Self {
            websocket: WebsocketTransport::with_message_limit(
                config,
                Some(MAX_PRE_APPLICATION_MESSAGE_LEN),
            )?,
            role: runtime.role,
            state,
            identity,
            bootstrap_psk: Self::derive_bootstrap_psk(runtime.default_token.as_bytes()),
            pairing: Arc::new(Mutex::new(())),
        })
    }

    fn hint(conn: &Self::Stream, opts: SocketOpts) {
        WebsocketTransport::hint_underlying(conn.get_inner().websocket(), opts)
    }

    async fn bind<T: ToSocketAddrs + Send + Sync>(&self, addr: T) -> Result<Self::Acceptor> {
        if self.role != TransportRole::Server {
            bail!("client websocket-noise transport cannot bind");
        }
        self.websocket.bind(addr).await
    }

    async fn accept(&self, listener: &Self::Acceptor) -> Result<(Self::RawStream, SocketAddr)> {
        self.websocket.accept(listener).await
    }

    async fn handshake(&self, raw: Self::RawStream) -> Result<Self::Stream> {
        if self.role != TransportRole::Server {
            bail!("client websocket-noise transport cannot accept handshakes");
        }
        time::timeout(HANDSHAKE_TIMEOUT, self.server_handshake(raw))
            .await
            .map_err(|_| anyhow!("websocket-noise handshake timed out"))?
    }

    async fn connect(&self, addr: &AddrMaybeCached) -> Result<Self::Stream> {
        if self.role != TransportRole::Client {
            bail!("server websocket-noise transport cannot connect");
        }
        if let Some(pin) = self.state.load_client_pin()? {
            return time::timeout(HANDSHAKE_TIMEOUT, self.client_connect(addr, Some(pin)))
                .await
                .map_err(|_| anyhow!("websocket-noise handshake timed out"))?;
        }

        let _pairing = self.pairing.lock().await;
        let pin = self.state.load_client_pin()?;
        time::timeout(HANDSHAKE_TIMEOUT, self.client_connect(addr, pin))
            .await
            .map_err(|_| anyhow!("websocket-noise handshake timed out"))?
    }
}
