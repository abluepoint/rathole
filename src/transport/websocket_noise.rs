use std::fmt::{Debug, Formatter};
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use sha2::{Digest, Sha256};
use tokio::net::{TcpListener, TcpStream, ToSocketAddrs};
use tokio::sync::Mutex;
use tokio::time;

use super::noise_pair::{Paired, Pairing, HANDSHAKE_TIMEOUT, MAX_PRE_APPLICATION_MESSAGE_LEN};
use super::websocket::WebsocketTunnel;
use super::websocket_noise_state::{ServerPin, StateStore};
use super::{AddrMaybeCached, SocketOpts, Transport, WebsocketTransport};
use crate::config::{TransportConfig, TransportRole};

pub struct WebsocketNoiseTransport {
    websocket: WebsocketTransport,
    role: TransportRole,
    auth: Pairing,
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
    ) -> Result<Paired<WebsocketTunnel>> {
        let websocket = self.websocket.connect(addr).await?;
        self.auth.initiate(websocket, pin).await
    }

    async fn server_handshake(&self, raw: TcpStream) -> Result<Paired<WebsocketTunnel>> {
        self.auth
            .respond(self.websocket.handshake(raw).await?)
            .await
    }
}

#[async_trait]
impl Transport for WebsocketNoiseTransport {
    type Acceptor = TcpListener;
    type RawStream = TcpStream;
    type Stream = Paired<WebsocketTunnel>;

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
            auth: Pairing {
                state,
                identity,
                bootstrap_psk: Self::derive_bootstrap_psk(runtime.default_token.as_bytes()),
                peer_to_peer: false,
            },
            pairing: Arc::new(Mutex::new(())),
        })
    }

    fn hint(conn: &Self::Stream, opts: SocketOpts) {
        WebsocketTransport::hint_underlying(conn.get_inner().get_inner().get_inner(), opts)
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
        if let Some(pin) = self.auth.state.load_client_pin()? {
            return time::timeout(HANDSHAKE_TIMEOUT, self.client_connect(addr, Some(pin)))
                .await
                .map_err(|_| anyhow!("websocket-noise handshake timed out"))?;
        }

        let _pairing = self.pairing.lock().await;
        let pin = self.auth.state.load_client_pin()?;
        time::timeout(HANDSHAKE_TIMEOUT, self.client_connect(addr, pin))
            .await
            .map_err(|_| anyhow!("websocket-noise handshake timed out"))?
    }
}
