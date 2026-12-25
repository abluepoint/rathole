//! Relay messages are inside the paired Noise stream. Both peers exchange
//! candidates before any UDP traffic to the other peer. No payload is raced.
use super::{Mode, Peer};
use crate::transport::noise::handshake_stream;
use crate::transport::noise_pair::{HandshakeGuard, IK_PATTERN};
use anyhow::{bail, ensure, Context, Result};
use quinn::{
    rustls, ClientConfig, Endpoint, RecvStream, SendStream, ServerConfig, TransportConfig,
};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use snowstorm::{Builder, NoiseStream, SnowstormError};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{self, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{lookup_host, UdpSocket};
use tokio::time::timeout;

const SETUP: Duration = Duration::from_millis(1100);
const DIAL: Duration = Duration::from_millis(2200);
const NAME: &str = "p2p.rathole.invalid";
const MAX_CERT: usize = 2048;

type Duplex = io::Join<RecvStream, SendStream>;

pub(super) struct Direct {
    _endpoint: Endpoint,
    pub stream: NoiseStream<HandshakeGuard<Duplex>>,
}

impl Direct {
    pub async fn finish(&self) {
        // Preserve the final response on a TCP half-close until acknowledged.
        let _ = timeout(DIAL, self.stream.get_inner().get_inner().writer().stopped()).await;
    }
}

struct Candidate {
    udp: UdpSocket,
    addr: SocketAddrV4,
    server: Option<ServerConfig>,
    certificate: Vec<u8>,
}

fn transport() -> Arc<TransportConfig> {
    let mut config = TransportConfig::default();
    config
        .max_concurrent_bidi_streams(1u8.into())
        .max_concurrent_uni_streams(0u8.into())
        .datagram_receive_buffer_size(None)
        .keep_alive_interval(Some(Duration::from_secs(10)));
    Arc::new(config)
}

async fn resolve(addr: &str) -> Result<SocketAddr> {
    lookup_host(addr)
        .await?
        .find(SocketAddr::is_ipv4)
        .context("no IPv4 address")
}

impl Peer {
    async fn candidate(&self) -> Result<Candidate> {
        let udp = UdpSocket::bind("0.0.0.0:0").await?;
        let addr = if let Some(stun) = &self.settings.stun_server {
            let mut client = stunclient::StunClient::new(resolve(stun).await?);
            client.set_timeout(Duration::from_millis(850));
            client.query_external_address_async(&udp).await?
        } else {
            // Kernel route lookup only. No public discovery service by default.
            let route = UdpSocket::bind("0.0.0.0:0").await?;
            route.connect(resolve(&self.relay).await?).await?;
            SocketAddr::new(route.local_addr()?.ip(), udp.local_addr()?.port())
        };
        let SocketAddr::V4(addr) = addr else {
            bail!("no IPv4 candidate")
        };
        let mut certificate = vec![];
        let mut server = None;
        if !self.visitor() {
            let cert = rcgen::generate_simple_self_signed(vec![NAME.into()])?;
            certificate = cert.cert.der().to_vec();
            let private = PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
            let mut config = ServerConfig::with_single_cert(
                vec![CertificateDer::from(certificate.clone())],
                private.into(),
            )?;
            config.transport_config(transport());
            config.migration(false);
            server = Some(config);
        }
        Ok(Candidate {
            udp,
            addr,
            server,
            certificate,
        })
    }

    pub(super) async fn negotiate<T: AsyncRead + AsyncWrite + Unpin>(
        &self,
        relay: &mut T,
    ) -> Result<Option<Direct>> {
        let mode = self.settings.mode;
        let policy = match mode {
            Mode::Auto => 0,
            Mode::Direct => 1,
            Mode::Relay => 2,
        };
        let remote = exchange(relay, policy).await?;
        ensure!(remote <= 2, "invalid P2P policy");
        let strict = mode == Mode::Direct || remote == 1;
        if mode == Mode::Relay || remote == 2 {
            ensure!(!strict, "incompatible P2P policies");
            return Ok(None);
        }

        let local = timeout(SETUP, self.candidate())
            .await
            .ok()
            .and_then(Result::ok);
        let available = exchange(relay, u8::from(local.is_some())).await?;
        ensure!(available <= 1, "invalid candidate status");
        let Some(local) = local.filter(|_| available == 1) else {
            ensure!(!strict, "direct address unavailable");
            return Ok(None);
        };
        let peer = local.exchange_address(relay).await?;
        let mut binding = [0u8; 32];
        let cert = if self.visitor() {
            relay.read_exact(&mut binding).await?;
            let n = relay.read_u16().await? as usize;
            ensure!(
                (1..=MAX_CERT).contains(&n),
                "invalid P2P certificate length"
            );
            let mut bytes = vec![0; n];
            relay.read_exact(&mut bytes).await?;
            bytes
        } else {
            binding = rand::random();
            relay.write_all(&binding).await?;
            relay.write_u16(local.certificate.len() as u16).await?;
            relay.write_all(&local.certificate).await?;
            relay.flush().await?;
            Vec::new()
        };

        // Only absence of a network path allows fallback. A failed Noise
        // authentication, malformed record or untrusted certificate aborts.
        let direct = match timeout(DIAL, local.connect(peer, cert)).await {
            Ok(Ok((endpoint, io))) => {
                let pin = self
                    .auth
                    .state
                    .load_client_pin()?
                    .context("peer pin missing")?;
                let prologue = [b"rathole/p2p/direct/v1\0".as_slice(), &binding].concat();
                let builder = Builder::new(IK_PATTERN.parse()?)
                    .local_private_key(&self.auth.identity.private_key)
                    .prologue(&prologue);
                let state = if self.visitor() {
                    builder
                        .remote_public_key(&pin.public_key)
                        .build_initiator()?
                } else {
                    builder.build_responder()?
                };
                let mut stream = timeout(
                    DIAL,
                    handshake_stream(HandshakeGuard::new(io), state, |key| {
                        if key == pin.public_key {
                            Ok(())
                        } else {
                            Err(SnowstormError::HandshakeError(
                                "direct peer mismatch".into(),
                            ))
                        }
                    }),
                )
                .await
                .context("direct Noise handshake timed out")??;
                stream.get_inner_mut().disable();
                Some(Direct {
                    _endpoint: endpoint,
                    stream,
                })
            }
            Ok(Err(err))
                if err.is::<std::io::Error>()
                    || matches!(
                        err.downcast_ref::<quinn::ConnectionError>(),
                        Some(quinn::ConnectionError::TimedOut | quinn::ConnectionError::Reset)
                    ) =>
            {
                tracing::debug!(%err, "UDP path unavailable");
                None
            }
            Ok(Err(err)) => return Err(err),
            Err(_) => None,
        };
        let ready = exchange(relay, u8::from(direct.is_some())).await?;
        ensure!(ready <= 1, "invalid P2P commit");
        let selected = direct.filter(|_| ready == 1);
        ensure!(
            !strict || selected.is_some(),
            "direct-only connection failed"
        );
        Ok(selected)
    }
}

async fn exchange<T: AsyncRead + AsyncWrite + Unpin>(io: &mut T, value: u8) -> Result<u8> {
    io.write_u8(value).await?;
    io.flush().await?;
    Ok(io.read_u8().await?)
}

impl Candidate {
    async fn exchange_address<T: AsyncRead + AsyncWrite + Unpin>(
        &self,
        io: &mut T,
    ) -> Result<SocketAddr> {
        io.write_u32(u32::from(*self.addr.ip())).await?;
        io.write_u16(self.addr.port()).await?;
        io.flush().await?;
        let ip = Ipv4Addr::from(io.read_u32().await?);
        let port = io.read_u16().await?;
        ensure!(
            !ip.is_unspecified()
                && !ip.is_broadcast()
                && !ip.is_multicast()
                && !ip.is_link_local()
                && (!ip.is_loopback() || self.addr.ip().is_loopback())
                && port >= 1024,
            "invalid peer candidate"
        );
        Ok(SocketAddrV4::new(ip, port).into())
    }

    async fn connect(self, peer: SocketAddr, certificate: Vec<u8>) -> Result<(Endpoint, Duplex)> {
        // Reuse exactly the STUN socket for simultaneous punching and QUIC.
        for _ in 0..3 {
            self.udp.send_to(&[0], peer).await?;
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let provider = self.server.is_some();
        let mut endpoint = Endpoint::new(
            Default::default(),
            self.server,
            self.udp.into_std()?,
            Arc::new(quinn::TokioRuntime),
        )?;
        let (send, recv) = if provider {
            loop {
                let incoming = endpoint.accept().await.context("QUIC listener closed")?;
                if incoming.remote_address() == peer {
                    break incoming.await?.accept_bi().await?;
                }
                incoming.ignore();
            }
        } else {
            let mut roots = rustls::RootCertStore::empty();
            roots.add(CertificateDer::from(certificate))?;
            let mut config = ClientConfig::with_root_certificates(Arc::new(roots))?;
            config.transport_config(transport());
            endpoint.set_default_client_config(config);
            endpoint.connect(peer, NAME)?.await?.open_bi().await?
        };
        Ok((endpoint, io::join(recv, send)))
    }
}
