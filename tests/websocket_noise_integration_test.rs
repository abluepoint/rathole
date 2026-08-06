#![cfg(all(
    feature = "client",
    feature = "server",
    feature = "noise",
    any(feature = "websocket-native-tls", feature = "websocket-rustls")
))]

use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tokio::io::{copy, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::broadcast;
use tokio::time;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const MARKER: &[u8] = b"websocket-noise-integration-marker";

fn temp_root(kind: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "rathole-websocket-noise-{kind}-{}-{}",
        std::process::id(),
        rand::random::<u64>()
    ))
}

fn write_config(
    path: &Path,
    tunnel_addr: SocketAddr,
    local_addr: SocketAddr,
    exposed_addr: SocketAddr,
    service_type: &str,
) -> Result<()> {
    fs::write(
        path,
        format!(
            r#"
[client]
remote_addr = "{tunnel_addr}"
default_token = "{TOKEN}"

[client.transport]
type = "websocket-noise"

[client.transport.websocket]
tls = false
path = "/integration/tunnel"

[client.services.echo]
type = "{service_type}"
local_addr = "{local_addr}"

[server]
bind_addr = "{tunnel_addr}"
default_token = "{TOKEN}"

[server.transport]
type = "websocket-noise"

[server.transport.websocket]
tls = false
path = "/integration/tunnel"

[server.services.echo]
type = "{service_type}"
bind_addr = "{exposed_addr}"
"#
        ),
    )?;
    Ok(())
}

async fn spawn_rathole(
    config_path: PathBuf,
    client_state: PathBuf,
    server_state: PathBuf,
) -> (
    broadcast::Sender<bool>,
    tokio::task::JoinHandle<Result<()>>,
    broadcast::Sender<bool>,
    tokio::task::JoinHandle<Result<()>>,
) {
    let (client_shutdown, client_rx) = broadcast::channel(1);
    let (server_shutdown, server_rx) = broadcast::channel(1);
    let client_config = config_path.clone();
    let server = tokio::spawn(async move {
        rathole::run(
            rathole::Cli {
                config_path: Some(config_path),
                state_dir: Some(server_state),
                server: true,
                ..Default::default()
            },
            server_rx,
        )
        .await
    });
    time::sleep(Duration::from_millis(200)).await;
    let client = tokio::spawn(async move {
        rathole::run(
            rathole::Cli {
                config_path: Some(client_config),
                state_dir: Some(client_state),
                client: true,
                ..Default::default()
            },
            client_rx,
        )
        .await
    });
    (client_shutdown, client, server_shutdown, server)
}

async fn shutdown_pair(
    client_shutdown: broadcast::Sender<bool>,
    client: tokio::task::JoinHandle<Result<()>>,
    server_shutdown: broadcast::Sender<bool>,
    server: tokio::task::JoinHandle<Result<()>>,
) -> Result<()> {
    let _ = client_shutdown.send(true);
    let _ = server_shutdown.send(true);
    time::timeout(Duration::from_secs(5), async {
        client.await??;
        server.await??;
        anyhow::Ok(())
    })
    .await
    .context("rathole pair did not shut down")??;
    Ok(())
}

async fn assert_tcp_forwarding(exposed_addr: SocketAddr) -> Result<()> {
    let deadline = time::Instant::now() + Duration::from_secs(8);
    loop {
        match TcpStream::connect(exposed_addr).await {
            Ok(mut stream) => {
                stream.write_all(MARKER).await?;
                let mut echoed = vec![0u8; MARKER.len()];
                time::timeout(Duration::from_secs(2), stream.read_exact(&mut echoed)).await??;
                if echoed == MARKER {
                    return Ok(());
                }
            }
            Err(_) if time::Instant::now() < deadline => {
                time::sleep(Duration::from_millis(100)).await;
            }
            Err(error) => return Err(error.into()),
        }
        if time::Instant::now() >= deadline {
            bail!("TCP forwarding did not become ready");
        }
    }
}

async fn assert_udp_forwarding(exposed_addr: SocketAddr) -> Result<()> {
    let socket = UdpSocket::bind("127.0.0.1:0").await?;
    socket.connect(exposed_addr).await?;
    let deadline = time::Instant::now() + Duration::from_secs(8);
    loop {
        socket.send(MARKER).await?;
        let mut echoed = vec![0u8; MARKER.len()];
        if let Ok(Ok(size)) =
            time::timeout(Duration::from_millis(500), socket.recv(&mut echoed)).await
        {
            if size == MARKER.len() && echoed == MARKER {
                return Ok(());
            }
        }
        if time::Instant::now() >= deadline {
            bail!("UDP forwarding did not become ready");
        }
    }
}

#[tokio::test]
async fn tcp_forwarding_works_after_automatic_pairing() -> Result<()> {
    let root = temp_root("tcp");
    fs::create_dir_all(&root)?;
    let config_path = root.join("config.toml");
    let tunnel_reservation = TcpListener::bind("127.0.0.1:0").await?;
    let exposed_reservation = TcpListener::bind("127.0.0.1:0").await?;
    let tunnel_addr = tunnel_reservation.local_addr()?;
    let exposed_addr = exposed_reservation.local_addr()?;
    let echo_listener = TcpListener::bind("127.0.0.1:0").await?;
    let local_addr = echo_listener.local_addr()?;
    let echo = tokio::spawn(async move {
        loop {
            let (mut stream, _) = echo_listener.accept().await?;
            tokio::spawn(async move {
                let (mut read, mut write) = stream.split();
                let _ = copy(&mut read, &mut write).await;
            });
        }
        #[allow(unreachable_code)]
        anyhow::Ok(())
    });
    write_config(&config_path, tunnel_addr, local_addr, exposed_addr, "tcp")?;
    drop(tunnel_reservation);
    drop(exposed_reservation);
    let client_state = root.join("client");
    let server_state = root.join("server");

    let running = spawn_rathole(
        config_path.clone(),
        client_state.clone(),
        server_state.clone(),
    )
    .await;
    assert_tcp_forwarding(exposed_addr)
        .await
        .context("paired TCP lifecycle")?;

    assert!(client_state.join("client-server-pin.toml").exists());
    assert!(server_state.join("server-clients.toml").exists());
    shutdown_pair(running.0, running.1, running.2, running.3).await?;
    echo.abort();
    fs::remove_dir_all(root)?;
    Ok(())
}

#[tokio::test]
async fn udp_forwarding_works_after_automatic_pairing() -> Result<()> {
    let root = temp_root("udp");
    fs::create_dir_all(&root)?;
    let config_path = root.join("config.toml");
    let tunnel_reservation = TcpListener::bind("127.0.0.1:0").await?;
    let exposed_reservation = UdpSocket::bind("127.0.0.1:0").await?;
    let tunnel_addr = tunnel_reservation.local_addr()?;
    let exposed_addr = exposed_reservation.local_addr()?;
    let echo_socket = UdpSocket::bind("127.0.0.1:0").await?;
    let local_addr = echo_socket.local_addr()?;
    let echo = tokio::spawn(async move {
        let mut buffer = [0u8; 2048];
        loop {
            let (size, peer) = echo_socket.recv_from(&mut buffer).await?;
            echo_socket.send_to(&buffer[..size], peer).await?;
        }
        #[allow(unreachable_code)]
        anyhow::Ok(())
    });
    write_config(&config_path, tunnel_addr, local_addr, exposed_addr, "udp")?;
    drop(tunnel_reservation);
    drop(exposed_reservation);
    let client_state = root.join("client");
    let server_state = root.join("server");

    let running = spawn_rathole(
        config_path.clone(),
        client_state.clone(),
        server_state.clone(),
    )
    .await;
    assert_udp_forwarding(exposed_addr).await?;

    assert!(client_state.join("client-server-pin.toml").exists());
    assert!(server_state.join("server-clients.toml").exists());
    shutdown_pair(running.0, running.1, running.2, running.3).await?;
    echo.abort();
    fs::remove_dir_all(root)?;
    Ok(())
}
