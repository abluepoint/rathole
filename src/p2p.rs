//! A TCP service can opt in to a Noise-protected visitor. The existing
//! rathole relay carries pairing, path selection, and (if needed) ciphertext.
mod direct;

use std::{net::SocketAddr, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{copy_bidirectional, AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tracing::{info, warn};

use crate::config::{ClientServiceConfig, MaskedString, ServiceType, TransportType};
use crate::transport::{
    noise_pair::{Pairing, HANDSHAKE_TIMEOUT},
    websocket_noise_state::StateStore,
};

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Role {
    Provider,
    Visitor,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    #[default]
    Auto,
    Direct,
    Relay,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    role: Role,
    #[serde(default)]
    mode: Mode,
    secret: MaskedString,
    stun_server: Option<String>,
    #[serde(skip)]
    pub state_dir: PathBuf,
}

impl Settings {
    pub fn visitor(&self) -> bool {
        self.role == Role::Visitor
    }

    pub fn key_id(&self) -> String {
        format!("p2p-{:x}", Sha256::digest(self.secret.as_bytes()))
    }

    pub fn validate(
        &self,
        service: &ClientServiceConfig,
        transport: TransportType,
        default_token: Option<&MaskedString>,
    ) -> Result<()> {
        ensure!(
            service.service_type == ServiceType::Tcp,
            "P2P requires a TCP service"
        );
        ensure!(
            self.secret.len() == 64
                && self
                    .secret
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "P2P requires a random 32-byte secret encoded as lowercase hex"
        );
        ensure!(
            service.token.as_ref() != Some(&self.secret) && default_token != Some(&self.secret),
            "P2P key must be independent from the relay token"
        );
        if self.visitor() {
            ensure!(
                transport == TransportType::Tcp && service.token.is_none(),
                "visitors connect to the relay's forwarded TCP port without a service token"
            );
            let addr: SocketAddr = service.local_addr.parse()?;
            ensure!(
                addr.ip().is_loopback() && addr.port() != 0,
                "visitor must listen on a loopback port"
            );
        }
        if let Some(stun) = &self.stun_server {
            ensure!(
                stun.rsplit_once(':')
                    .is_some_and(|(host, port)| !host.is_empty()
                        && host
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"-.".contains(&c))
                        && port.parse::<u16>().is_ok_and(|n| n > 0)),
                "invalid STUN server"
            );
        }
        Ok(())
    }
}

pub struct Peer {
    auth: Pairing,
    first: Mutex<()>,
    settings: Settings,
    local: String,
    relay: String,
}

impl Peer {
    pub fn open(service: &ClientServiceConfig, relay: &str) -> Result<Option<Arc<Self>>> {
        let Some(settings) = &service.p2p else {
            return Ok(None);
        };
        let state = Arc::new(StateStore::open(&settings.state_dir)?);
        let mut digest = Sha256::new();
        digest.update(b"rathole/p2p/bootstrap-psk/v1\0");
        digest.update(hex::decode(settings.secret.as_bytes())?);
        let auth = Pairing {
            identity: state.load_or_create_peer_identity()?,
            state,
            bootstrap_psk: digest.finalize().into(),
            peer_to_peer: true,
        };
        Ok(Some(Arc::new(Self {
            auth,
            first: Mutex::new(()),
            settings: settings.clone(),
            local: service.local_addr.clone(),
            relay: relay.to_owned(),
        })))
    }

    pub fn visitor(&self) -> bool {
        self.settings.visitor()
    }

    // The local supervisor supplies a private, per-process destination.
    fn report(&self, value: &str) {
        if self.visitor() {
            if let Some(path) = std::env::var_os("RATHOLE_P2P_STATUS") {
                let _ = std::fs::write(path, value);
            }
        }
    }

    pub async fn listen(self: &Arc<Self>) -> Result<()> {
        let listener = TcpListener::bind(&self.local).await?;
        self.report("listening");
        info!(address = %self.local, "P2P visitor listening");
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                _ = tasks.join_next(), if !tasks.is_empty() => {}
                incoming = listener.accept(), if tasks.len() < 128 => {
                    let (local, _) = incoming?;
                    let peer = self.clone();
                    tasks.spawn(async move {
                        if let Err(error) = peer.visit(local).await {
                            peer.report("failed");
                            warn!(%error, "P2P visitor session failed");
                        }
                    });
                }
            }
        }
    }

    async fn visit(&self, local: TcpStream) -> Result<()> {
        let relay = timeout(HANDSHAKE_TIMEOUT, TcpStream::connect(&self.relay))
            .await
            .context("relay connection timed out")??;
        relay.set_nodelay(true)?;
        self.forward(relay, Some(local)).await
    }

    pub async fn forward<T: AsyncRead + AsyncWrite + Unpin>(
        &self,
        raw: T,
        local: Option<TcpStream>,
    ) -> Result<()> {
        let mut relay = timeout(HANDSHAKE_TIMEOUT, async {
            // Serialize first use up to the durable pin, not the whole session.
            let _guard = if self.auth.state.load_client_pin()?.is_none() {
                Some(self.first.lock().await)
            } else {
                None
            };
            if self.visitor() {
                self.auth
                    .initiate(raw, self.auth.state.load_client_pin()?)
                    .await
            } else {
                self.auth.respond(raw).await
            }
        })
        .await
        .context("P2P pairing timed out")??;

        let path = timeout(Duration::from_secs(8), self.negotiate(&mut relay))
            .await
            .context("P2P path selection timed out")??;
        // Do not touch the target, even for a probe, until both peers have
        // authenticated and committed to exactly one path.
        let mut local = match local {
            Some(local) => local,
            None => timeout(HANDSHAKE_TIMEOUT, TcpStream::connect(&self.local)).await??,
        };
        local.set_nodelay(true)?;
        if let Some(mut direct) = path {
            drop(relay);
            self.report("direct");
            info!("P2P route=direct");
            copy_bidirectional(&mut local, &mut direct.stream).await?;
            direct.finish().await;
        } else {
            self.report("relay");
            info!("P2P route=relay");
            copy_bidirectional(&mut local, &mut relay).await?;
        }
        Ok(())
    }
}
