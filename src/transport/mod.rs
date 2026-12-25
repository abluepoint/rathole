use crate::config::{ClientServiceConfig, ServerServiceConfig, TcpConfig, TransportConfig};
use crate::helper::{to_socket_addr, try_set_tcp_keepalive};
use anyhow::{Context, Result};
use async_trait::async_trait;
use std::fmt::{Debug, Display};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpStream, ToSocketAddrs};
use tracing::{error, trace};

pub const DEFAULT_NODELAY: bool = true;

pub const DEFAULT_KEEPALIVE_SECS: u64 = 20;
pub const DEFAULT_KEEPALIVE_INTERVAL: u64 = 8;

#[derive(Clone)]
pub struct AddrMaybeCached {
    pub addr: String,
    pub socket_addr: Option<SocketAddr>,
}

impl AddrMaybeCached {
    pub fn new(addr: &str) -> AddrMaybeCached {
        AddrMaybeCached {
            addr: addr.to_string(),
            socket_addr: None,
        }
    }

    pub async fn resolve(&mut self) -> Result<()> {
        match to_socket_addr(&self.addr).await {
            Ok(s) => {
                self.socket_addr = Some(s);
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
}

impl Display for AddrMaybeCached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.socket_addr {
            Some(s) => f.write_fmt(format_args!("{}", s)),
            None => f.write_str(&self.addr),
        }
    }
}

/// Specify a transport layer, like TCP, TLS
#[async_trait]
pub trait Transport: Debug + Send + Sync {
    type Acceptor: Send + Sync;
    type RawStream: Send + Sync;
    type Stream: 'static + AsyncRead + AsyncWrite + Unpin + Send + Sync + Debug;

    fn new(config: &TransportConfig) -> Result<Self>
    where
        Self: Sized;
    /// Provide the transport with socket options, which can be handled at the need of the transport
    fn hint(conn: &Self::Stream, opts: SocketOpts);
    async fn bind<T: ToSocketAddrs + Send + Sync>(&self, addr: T) -> Result<Self::Acceptor>;
    /// accept must be cancel safe
    async fn accept(&self, a: &Self::Acceptor) -> Result<(Self::RawStream, SocketAddr)>;
    async fn handshake(&self, conn: Self::RawStream) -> Result<Self::Stream>;
    async fn connect(&self, addr: &AddrMaybeCached) -> Result<Self::Stream>;
}

mod tcp;
pub use tcp::TcpTransport;

#[cfg(all(feature = "native-tls", feature = "rustls"))]
compile_error!("Only one of `native-tls` and `rustls` can be enabled");

#[cfg(feature = "native-tls")]
mod native_tls;
#[cfg(feature = "native-tls")]
use native_tls as tls;
#[cfg(feature = "rustls")]
mod rustls;
#[cfg(feature = "rustls")]
use rustls as tls;

#[cfg(any(feature = "native-tls", feature = "rustls"))]
pub(crate) use tls::TlsTransport;

#[cfg(feature = "noise")]
pub(crate) mod noise;
#[cfg(feature = "noise")]
pub use noise::NoiseTransport;

#[cfg(all(
    feature = "noise",
    any(
        feature = "p2p",
        feature = "websocket-native-tls",
        feature = "websocket-rustls"
    )
))]
pub(crate) mod noise_pair;
#[cfg(all(
    feature = "noise",
    any(
        feature = "p2p",
        feature = "websocket-native-tls",
        feature = "websocket-rustls"
    )
))]
pub(crate) mod websocket_noise_state;

#[cfg(any(feature = "websocket-native-tls", feature = "websocket-rustls"))]
mod websocket;
#[cfg(any(feature = "websocket-native-tls", feature = "websocket-rustls"))]
pub use websocket::WebsocketTransport;

#[cfg(all(
    feature = "noise",
    any(feature = "websocket-native-tls", feature = "websocket-rustls")
))]
mod websocket_noise;
#[cfg(all(
    feature = "noise",
    any(feature = "websocket-native-tls", feature = "websocket-rustls")
))]
pub use websocket_noise::WebsocketNoiseTransport;

#[derive(Debug, Clone, Copy)]
struct Keepalive {
    // tcp_keepalive_time if the underlying protocol is TCP
    pub keepalive_secs: u64,
    // tcp_keepalive_intvl if the underlying protocol is TCP
    pub keepalive_interval: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct SocketOpts {
    // None means do not change
    nodelay: Option<bool>,
    // keepalive must be Some or None at the same time, or the behavior will be platform-dependent
    keepalive: Option<Keepalive>,
}

impl SocketOpts {
    fn none() -> SocketOpts {
        SocketOpts {
            nodelay: None,
            keepalive: None,
        }
    }

    /// Socket options for the control channel
    pub fn for_control_channel() -> SocketOpts {
        SocketOpts {
            nodelay: Some(true),  // Always set nodelay for the control channel
            ..SocketOpts::none()  // None means do not change. Keepalive is set by TcpTransport
        }
    }
}

#[cfg(all(
    test,
    feature = "noise",
    any(feature = "websocket-native-tls", feature = "websocket-rustls")
))]
mod websocket_noise_integration_tests {
    use super::*;
    use crate::config::{MaskedString, TransportRole, TransportRuntimeConfig, TransportType};
    use futures_util::{SinkExt, StreamExt};
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;
    use tokio_tungstenite::{accept_hdr_async, connect_async, tungstenite::Message};

    fn config_with_token(
        role: TransportRole,
        state_dir: std::path::PathBuf,
        token: &str,
    ) -> TransportConfig {
        let mut config: TransportConfig = toml::from_str(
            r#"
type = "websocket-noise"

[websocket]
tls = false
path = "/tunnel"
"#,
        )
        .unwrap();
        assert_eq!(config.transport_type, TransportType::WebsocketNoise);
        config.runtime = Some(TransportRuntimeConfig {
            role,
            state_dir,
            default_token: MaskedString::from(token),
        });
        config
    }

    fn config(role: TransportRole, state_dir: std::path::PathBuf) -> TransportConfig {
        config_with_token(role, state_dir, "0123456789abcdef0123456789abcdef")
    }

    #[tokio::test]
    async fn first_pairing_returns_an_encrypted_duplex_stream() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!(
            "rathole-websocket-noise-loopback-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let server_dir = root.join("server");
        let client_dir = root.join("client");
        let server_transport =
            WebsocketNoiseTransport::new(&config(TransportRole::Server, server_dir.clone()))?;
        let listener = server_transport.bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let mut markers = Vec::new();
            for _ in 0..2 {
                let (raw, _) = server_transport.accept(&listener).await?;
                let mut stream = server_transport.handshake(raw).await?;
                let mut marker = [0u8; 24];
                stream.read_exact(&mut marker).await?;
                stream.write_all(&marker).await?;
                markers.push(marker);
            }
            anyhow::Ok(markers)
        });

        let client_transport =
            WebsocketNoiseTransport::new(&config(TransportRole::Client, client_dir.clone()))?;
        let mut client = client_transport
            .connect(&AddrMaybeCached::new(&addr.to_string()))
            .await?;
        let marker = *b"noise-inside-websocket!!";
        client.write_all(&marker).await?;
        let mut echoed = [0u8; 24];
        client.read_exact(&mut echoed).await?;
        assert_eq!(echoed, marker);
        drop(client);

        let registry_after_pairing = fs::read(server_dir.join("server-clients.toml"))?;
        let mut client = client_transport
            .connect(&AddrMaybeCached::new(&addr.to_string()))
            .await?;
        client.write_all(&marker).await?;
        client.read_exact(&mut echoed).await?;
        assert_eq!(echoed, marker);
        assert_eq!(server.await??, vec![marker, marker]);
        assert_eq!(
            fs::read(server_dir.join("server-clients.toml"))?,
            registry_after_pairing
        );
        assert!(client_dir.join("client-server-pin.toml").exists());
        assert!(server_dir.join("server-clients.toml").exists());

        drop(client);
        drop(client_transport);

        let server_transport =
            WebsocketNoiseTransport::new(&config(TransportRole::Server, server_dir.clone()))?;
        let listener = server_transport.bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let (raw, _) = server_transport.accept(&listener).await?;
            let mut stream = server_transport.handshake(raw).await?;
            let mut marker = [0u8; 24];
            stream.read_exact(&mut marker).await?;
            stream.write_all(&marker).await?;
            anyhow::Ok(marker)
        });
        let client_transport =
            WebsocketNoiseTransport::new(&config(TransportRole::Client, client_dir.clone()))?;
        let mut client = client_transport
            .connect(&AddrMaybeCached::new(&addr.to_string()))
            .await?;
        client.write_all(&marker).await?;
        client.read_exact(&mut echoed).await?;
        assert_eq!(echoed, marker);
        assert_eq!(server.await??, marker);

        drop(client);
        drop(client_transport);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn application_stream_preserves_payloads_larger_than_handshake_limit(
    ) -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!(
            "rathole-websocket-noise-large-payload-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let server_transport =
            WebsocketNoiseTransport::new(&config(TransportRole::Server, root.join("server")))?;
        let listener = server_transport.bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let payload = vec![0x5au8; 8193];
        let expected = payload.clone();
        let server = tokio::spawn(async move {
            let (raw, _) = server_transport.accept(&listener).await?;
            let mut stream = server_transport.handshake(raw).await?;
            let mut received = vec![0u8; expected.len()];
            stream.read_exact(&mut received).await?;
            stream.write_all(&received).await?;
            anyhow::Ok(received)
        });

        let client_transport =
            WebsocketNoiseTransport::new(&config(TransportRole::Client, root.join("client")))?;
        let mut client = client_transport
            .connect(&AddrMaybeCached::new(&addr.to_string()))
            .await?;
        client.write_all(&payload).await?;
        let mut echoed = vec![0u8; payload.len()];
        client.read_exact(&mut echoed).await?;

        assert_eq!(echoed, payload);
        assert_eq!(server.await??, payload);

        drop(client);
        drop(client_transport);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn oversized_pre_application_websocket_message_is_rejected() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!(
            "rathole-websocket-noise-oversized-handshake-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let server_transport =
            WebsocketNoiseTransport::new(&config(TransportRole::Server, root.join("server")))?;
        let listener = server_transport.bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let (raw, _) = server_transport.accept(&listener).await?;
            server_transport.handshake(raw).await
        });

        let (mut client, _) = connect_async(format!("ws://{addr}/tunnel")).await?;
        client.send(Message::Binary(vec![0u8; 4097])).await?;

        let result = tokio::time::timeout(std::time::Duration::from_secs(1), server).await??;
        assert!(result.is_err());

        drop(client);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn wrong_bootstrap_token_commits_no_trust_state() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!(
            "rathole-websocket-noise-wrong-token-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let server_dir = root.join("server");
        let client_dir = root.join("client");
        let server_transport =
            WebsocketNoiseTransport::new(&config(TransportRole::Server, server_dir.clone()))?;
        let listener = server_transport.bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let (raw, _) = server_transport.accept(&listener).await?;
            server_transport.handshake(raw).await
        });

        let client_transport = WebsocketNoiseTransport::new(&config_with_token(
            TransportRole::Client,
            client_dir.clone(),
            "fedcba9876543210fedcba9876543210",
        ))?;
        let client_result = client_transport
            .connect(&AddrMaybeCached::new(&addr.to_string()))
            .await;
        let server_result = server.await?;

        assert!(client_result.is_err());
        assert!(server_result.is_err());
        assert!(!client_dir.join("client-server-pin.toml").exists());
        assert!(!fs::read_to_string(server_dir.join("server-clients.toml"))?.contains("public_key"));

        drop(client_transport);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn invalid_server_pin_fails_without_pairing_fallback() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!(
            "rathole-websocket-noise-invalid-pin-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let server_dir = root.join("server");
        let client_dir = root.join("client");
        let server_transport =
            WebsocketNoiseTransport::new(&config(TransportRole::Server, server_dir.clone()))?;
        let listener = server_transport.bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let (raw, _) = server_transport.accept(&listener).await?;
            drop(server_transport.handshake(raw).await?);
            let (raw, _) = server_transport.accept(&listener).await?;
            anyhow::Ok(server_transport.handshake(raw).await)
        });

        let client_transport =
            WebsocketNoiseTransport::new(&config(TransportRole::Client, client_dir.clone()))?;
        drop(
            client_transport
                .connect(&AddrMaybeCached::new(&addr.to_string()))
                .await?,
        );
        let registry_after_pairing = fs::read(server_dir.join("server-clients.toml"))?;
        drop(client_transport);

        let pin_path = client_dir.join("client-server-pin.toml");
        let mut pin: toml::Value = toml::from_str(&fs::read_to_string(&pin_path)?)?;
        let invalid_key = [0x7bu8; 32];
        let table = pin
            .as_table_mut()
            .ok_or_else(|| anyhow::anyhow!("pin state must be a TOML table"))?;
        table.insert(
            "public_key".to_string(),
            toml::Value::String(base64::encode(invalid_key)),
        );
        table.insert(
            "fingerprint".to_string(),
            toml::Value::String(hex::encode(Sha256::digest(invalid_key))),
        );
        let invalid_pin_state = toml::to_string_pretty(&pin)?;
        fs::write(&pin_path, &invalid_pin_state)?;

        let client_transport =
            WebsocketNoiseTransport::new(&config(TransportRole::Client, client_dir.clone()))?;
        let client_result = client_transport
            .connect(&AddrMaybeCached::new(&addr.to_string()))
            .await;
        let server_result = server.await??;

        assert!(client_result.is_err());
        assert!(server_result.is_err());
        assert_eq!(
            fs::read(server_dir.join("server-clients.toml"))?,
            registry_after_pairing
        );
        assert_eq!(fs::read_to_string(pin_path)?, invalid_pin_state);

        drop(client_transport);
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[tokio::test]
    async fn relay_observes_only_ciphertext_across_pairing_ik_and_payload() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!(
            "rathole-websocket-noise-capture-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        let server_transport =
            WebsocketNoiseTransport::new(&config(TransportRole::Server, root.join("server")))?;
        let server_listener = server_transport.bind("127.0.0.1:0").await?;
        let server_addr = server_listener.local_addr()?;
        let server = tokio::spawn(async move {
            let mut received_messages = Vec::new();
            for _ in 0..2 {
                let (raw, _) = server_transport.accept(&server_listener).await?;
                let mut stream = server_transport.handshake(raw).await?;
                let hello = bincode::serialize(&crate::protocol::Hello::ControlChannelHello(
                    crate::protocol::CURRENT_PROTO_VERSION,
                    [0x41; crate::protocol::HASH_WIDTH_IN_BYTES],
                ))?;
                let auth = bincode::serialize(&crate::protocol::Auth(
                    [0x42; crate::protocol::HASH_WIDTH_IN_BYTES],
                ))?;
                let expected_len = hello.len() + auth.len() + 30;
                let mut received = vec![0u8; expected_len];
                stream.read_exact(&mut received).await?;
                stream.write_all(&received).await?;
                received_messages.push(received);
            }
            anyhow::Ok(received_messages)
        });

        let relay_listener = TcpListener::bind("127.0.0.1:0").await?;
        let relay_addr = relay_listener.local_addr()?;
        let captured = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let upgrade = Arc::new(std::sync::Mutex::new(String::new()));
        let relay_capture = captured.clone();
        let relay_upgrade = upgrade.clone();
        let relay = tokio::spawn(async move {
            for _ in 0..2 {
                let (client_tcp, _) = relay_listener.accept().await?;
                let relay_upgrade = relay_upgrade.clone();
                let client_ws = accept_hdr_async(
                    client_tcp,
                    move |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
                          response| {
                        let mut observed = relay_upgrade.lock().unwrap();
                        observed.push_str(&format!("{:?}\n", request.headers()));
                        Ok(response)
                    },
                )
                .await?;
                let (server_ws, _) = connect_async(format!("ws://{server_addr}/tunnel")).await?;
                let (mut client_write, mut client_read) = client_ws.split();
                let (mut server_write, mut server_read) = server_ws.split();
                loop {
                    tokio::select! {
                        message = client_read.next() => match message {
                            Some(Ok(message)) => {
                                if let Message::Binary(body) = &message {
                                    relay_capture.lock().await.push(body.clone());
                                }
                                server_write.send(message).await?;
                            }
                            _ => break,
                        },
                        message = server_read.next() => match message {
                            Some(Ok(message)) => {
                                if let Message::Binary(body) = &message {
                                    relay_capture.lock().await.push(body.clone());
                                }
                                client_write.send(message).await?;
                            }
                            _ => break,
                        },
                    }
                }
            }
            anyhow::Ok(())
        });

        let client_transport =
            WebsocketNoiseTransport::new(&config(TransportRole::Client, root.join("client")))?;
        let hello = bincode::serialize(&crate::protocol::Hello::ControlChannelHello(
            crate::protocol::CURRENT_PROTO_VERSION,
            [0x41; crate::protocol::HASH_WIDTH_IN_BYTES],
        ))?;
        let auth = bincode::serialize(&crate::protocol::Auth(
            [0x42; crate::protocol::HASH_WIDTH_IN_BYTES],
        ))?;
        let marker = b"known-forwarded-payload-marker";
        let mut plaintext = hello.clone();
        plaintext.extend_from_slice(&auth);
        plaintext.extend_from_slice(marker);
        for _ in 0..2 {
            let mut client = client_transport
                .connect(&AddrMaybeCached::new(&relay_addr.to_string()))
                .await?;
            client.write_all(&plaintext).await?;
            let mut echoed = vec![0u8; plaintext.len()];
            client.read_exact(&mut echoed).await?;
            assert_eq!(echoed, plaintext);
        }
        assert_eq!(server.await??, vec![plaintext.clone(), plaintext.clone()]);

        let bodies = captured.lock().await.clone();
        let concatenated: Vec<u8> = bodies.iter().flatten().copied().collect();
        for needle in [
            b"0123456789abcdef0123456789abcdef".as_slice(),
            hello.as_slice(),
            auth.as_slice(),
            marker.as_slice(),
        ] {
            assert!(!bodies
                .iter()
                .any(|body| body.windows(needle.len()).any(|part| part == needle)));
            assert!(!concatenated
                .windows(needle.len())
                .any(|part| part == needle));
        }
        let upgrade = upgrade.lock().unwrap().to_ascii_lowercase();
        assert!(!upgrade.contains("rathole"));
        assert!(!upgrade.contains("sec-websocket-protocol"));

        relay.abort();
        fs::remove_dir_all(root)?;
        Ok(())
    }
}

impl SocketOpts {
    pub fn from_cfg(cfg: &TcpConfig) -> SocketOpts {
        SocketOpts {
            nodelay: Some(cfg.nodelay),
            keepalive: Some(Keepalive {
                keepalive_secs: cfg.keepalive_secs,
                keepalive_interval: cfg.keepalive_interval,
            }),
        }
    }

    pub fn from_client_cfg(cfg: &ClientServiceConfig) -> SocketOpts {
        SocketOpts {
            nodelay: cfg.nodelay,
            ..SocketOpts::none()
        }
    }

    pub fn from_server_cfg(cfg: &ServerServiceConfig) -> SocketOpts {
        SocketOpts {
            nodelay: cfg.nodelay,
            ..SocketOpts::none()
        }
    }

    pub fn apply(&self, conn: &TcpStream) {
        if let Some(v) = self.keepalive {
            let keepalive_duration = Duration::from_secs(v.keepalive_secs);
            let keepalive_interval = Duration::from_secs(v.keepalive_interval);

            if let Err(e) = try_set_tcp_keepalive(conn, keepalive_duration, keepalive_interval)
                .with_context(|| "Failed to set keepalive")
            {
                error!("{:#}", e);
            }
        }

        if let Some(nodelay) = self.nodelay {
            trace!("Set nodelay {}", nodelay);
            if let Err(e) = conn
                .set_nodelay(nodelay)
                .with_context(|| "Failed to set nodelay")
            {
                error!("{:#}", e);
            }
        }
    }
}
