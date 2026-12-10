use core::result::Result;
use std::io::{Error, ErrorKind};
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{ready, Context, Poll};

use super::{AddrMaybeCached, SocketOpts, TcpTransport, TlsTransport, Transport};
use crate::config::TransportConfig;
use anyhow::{anyhow, Context as _};
use async_trait::async_trait;
use bytes::Bytes;
use futures_core::stream::Stream;
use futures_sink::Sink;
use tokio::io::{AsyncBufRead, AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream, ToSocketAddrs};

#[cfg(any(feature = "native-tls", feature = "rustls"))]
use super::tls::get_tcpstream;
#[cfg(any(feature = "native-tls", feature = "rustls"))]
use super::tls::TlsStream;

use tokio_tungstenite::tungstenite::protocol::{Message, WebSocketConfig};
use tokio_tungstenite::{
    accept_hdr_async_with_config, client_async_with_config,
    tungstenite::{
        handshake::server::{Request, Response},
        http::StatusCode,
    },
    WebSocketStream,
};
use tokio_util::io::StreamReader;
use url::Url;

#[derive(Debug)]
enum TransportStream {
    Insecure(TcpStream),
    Secure(TlsStream<TcpStream>),
}

impl TransportStream {
    fn get_tcpstream(&self) -> &TcpStream {
        match self {
            TransportStream::Insecure(s) => s,
            TransportStream::Secure(s) => get_tcpstream(s),
        }
    }
}

impl AsyncRead for TransportStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            TransportStream::Insecure(s) => Pin::new(s).poll_read(cx, buf),
            TransportStream::Secure(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for TransportStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<Result<usize, std::io::Error>> {
        match self.get_mut() {
            TransportStream::Insecure(s) => Pin::new(s).poll_write(cx, buf),
            TransportStream::Secure(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), std::io::Error>> {
        match self.get_mut() {
            TransportStream::Insecure(s) => Pin::new(s).poll_flush(cx),
            TransportStream::Secure(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), std::io::Error>> {
        match self.get_mut() {
            TransportStream::Insecure(s) => Pin::new(s).poll_shutdown(cx),
            TransportStream::Secure(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

#[derive(Debug)]
struct StreamWrapper {
    inner: WebSocketStream<TransportStream>,
}

impl Stream for StreamWrapper {
    type Item = Result<Bytes, Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match Pin::new(&mut self.get_mut().inner).poll_next(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(Err(err))) => {
                Poll::Ready(Some(Err(Error::new(ErrorKind::Other, err))))
            }
            Poll::Ready(Some(Ok(res))) => {
                if let Message::Binary(b) = res {
                    Poll::Ready(Some(Ok(Bytes::from(b))))
                } else {
                    Poll::Ready(Some(Err(Error::new(
                        ErrorKind::InvalidData,
                        "unexpected frame",
                    ))))
                }
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

#[derive(Debug)]
pub struct WebsocketTunnel {
    inner: StreamReader<StreamWrapper, Bytes>,
    write_message_limit: Option<usize>,
}

impl AsyncRead for WebsocketTunnel {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

impl AsyncBufRead for WebsocketTunnel {
    fn poll_fill_buf(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<&[u8]>> {
        Pin::new(&mut self.get_mut().inner).poll_fill_buf(cx)
    }

    fn consume(self: Pin<&mut Self>, amt: usize) {
        Pin::new(&mut self.get_mut().inner).consume(amt)
    }
}

impl AsyncWrite for WebsocketTunnel {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<Result<usize, std::io::Error>> {
        let this = self.get_mut();
        let write_len = this
            .write_message_limit
            .map_or(buf.len(), |limit| buf.len().min(limit));
        if write_len == 0 {
            return Poll::Ready(Ok(0));
        }
        let sw = this.inner.get_mut();
        ready!(Pin::new(&mut sw.inner)
            .poll_ready(cx)
            .map_err(|err| Error::new(ErrorKind::Other, err)))?;

        match Pin::new(&mut sw.inner).start_send(Message::Binary(buf[..write_len].to_vec())) {
            Ok(()) => Poll::Ready(Ok(write_len)),
            Err(e) => Poll::Ready(Err(Error::new(ErrorKind::Other, e))),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        Pin::new(&mut self.get_mut().inner.get_mut().inner)
            .poll_flush(cx)
            .map_err(|err| Error::new(ErrorKind::Other, err))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Error>> {
        Pin::new(&mut self.get_mut().inner.get_mut().inner)
            .poll_close(cx)
            .map_err(|err| Error::new(ErrorKind::Other, err))
    }
}

#[derive(Debug)]
enum SubTransport {
    Secure(TlsTransport),
    Insecure(TcpTransport),
}

#[derive(Debug)]
pub struct WebsocketTransport {
    sub: SubTransport,
    conf: WebSocketConfig,
    path: String,
    write_message_limit: Option<usize>,
}

impl WebsocketTransport {
    pub(crate) fn with_message_limit(
        config: &TransportConfig,
        message_limit: Option<usize>,
    ) -> anyhow::Result<Self> {
        let wsconfig = config
            .websocket
            .as_ref()
            .ok_or_else(|| anyhow!("Missing websocket config"))?;

        let mut conf = WebSocketConfig {
            write_buffer_size: 0,
            ..WebSocketConfig::default()
        };
        if let Some(limit) = message_limit {
            conf.max_message_size = Some(limit);
            conf.max_frame_size = Some(limit);
        }
        let sub = match wsconfig.tls {
            true => SubTransport::Secure(TlsTransport::new(config)?),
            false => SubTransport::Insecure(TcpTransport::new(config)?),
        };
        Ok(Self {
            sub,
            conf,
            path: wsconfig.path.clone(),
            write_message_limit: message_limit,
        })
    }

    pub(crate) fn hint_underlying(conn: &WebsocketTunnel, opt: SocketOpts) {
        opt.apply(conn.inner.get_ref().inner.get_ref().get_tcpstream())
    }
}

#[async_trait]
impl Transport for WebsocketTransport {
    type Acceptor = TcpListener;
    type RawStream = TcpStream;
    type Stream = WebsocketTunnel;

    fn new(config: &TransportConfig) -> anyhow::Result<Self> {
        Self::with_message_limit(config, None)
    }

    fn hint(conn: &Self::Stream, opt: SocketOpts) {
        Self::hint_underlying(conn, opt)
    }

    async fn bind<A: ToSocketAddrs + Send + Sync>(
        &self,
        addr: A,
    ) -> anyhow::Result<Self::Acceptor> {
        TcpListener::bind(addr).await.map_err(Into::into)
    }

    async fn accept(&self, a: &Self::Acceptor) -> anyhow::Result<(Self::RawStream, SocketAddr)> {
        let (s, addr) = match &self.sub {
            SubTransport::Insecure(t) => t.accept(a).await?,
            SubTransport::Secure(t) => t.accept(a).await?,
        };
        Ok((s, addr))
    }

    async fn handshake(&self, conn: Self::RawStream) -> anyhow::Result<Self::Stream> {
        let tsream = match &self.sub {
            SubTransport::Insecure(t) => TransportStream::Insecure(t.handshake(conn).await?),
            SubTransport::Secure(t) => TransportStream::Secure(t.handshake(conn).await?),
        };
        let expected_path = self.path.clone();
        let callback = move |request: &Request, response: Response| {
            if request.uri().path() == expected_path {
                Ok(response)
            } else {
                Err(Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .body(None)
                    .expect("valid HTTP 404 response"))
            }
        };
        let wsstream = accept_hdr_async_with_config(tsream, callback, Some(self.conf))
            .await
            .with_context(|| format!("WebSocket upgrade failed (expected path {})", self.path))?;
        let tun = WebsocketTunnel {
            inner: StreamReader::new(StreamWrapper { inner: wsstream }),
            write_message_limit: self.write_message_limit,
        };
        Ok(tun)
    }

    async fn connect(&self, addr: &AddrMaybeCached) -> anyhow::Result<Self::Stream> {
        let u = format!("ws://{}{}", &addr.addr.as_str(), self.path);
        let url = Url::parse(&u)?;
        let tstream = match &self.sub {
            SubTransport::Insecure(t) => TransportStream::Insecure(t.connect(addr).await?),
            SubTransport::Secure(t) => TransportStream::Secure(t.connect(addr).await?),
        };
        let (wsstream, _) = client_async_with_config(url, tstream, Some(self.conf))
            .await
            .with_context(|| format!("WebSocket upgrade failed (configured path {})", self.path))?;
        let tun = WebsocketTunnel {
            inner: StreamReader::new(StreamWrapper { inner: wsstream }),
            write_message_limit: self.write_message_limit,
        };
        Ok(tun)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::oneshot;
    use tokio_tungstenite::{
        accept_hdr_async, connect_async,
        tungstenite::{
            handshake::server::{Request, Response},
            Error as TungsteniteError,
        },
    };

    fn websocket_transport_config(path: &str) -> TransportConfig {
        toml::from_str(&format!(
            r#"
type = "websocket"

[websocket]
tls = false
path = "{}"
"#,
            path
        ))
        .unwrap()
    }

    async fn spawn_websocket_server(
        path: &str,
    ) -> anyhow::Result<(
        SocketAddr,
        tokio::task::JoinHandle<anyhow::Result<WebsocketTunnel>>,
    )> {
        let transport = WebsocketTransport::new(&websocket_transport_config(path))?;
        let listener = transport.bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let server = tokio::spawn(async move {
            let (stream, _) = transport.accept(&listener).await?;
            transport.handshake(stream).await
        });
        Ok((addr, server))
    }

    #[tokio::test]
    async fn client_uses_configured_websocket_path() -> anyhow::Result<()> {
        let config = websocket_transport_config("/_rathole-test/ws");
        let transport = WebsocketTransport::new(&config)?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let (path_tx, path_rx) = oneshot::channel();
        let (done_tx, done_rx) = oneshot::channel();

        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let callback = move |request: &Request, response: Response| {
                path_tx.send(request.uri().path().to_string()).unwrap();
                Ok(response)
            };
            let websocket = accept_hdr_async(stream, callback).await.unwrap();
            let _ = done_rx.await;
            drop(websocket);
        });

        let addr = AddrMaybeCached::new(&addr.to_string());
        let client = transport.connect(&addr).await?;
        let observed_path = path_rx.await?;
        done_tx.send(()).unwrap();
        drop(client);
        server.await?;

        assert_eq!(observed_path, "/_rathole-test/ws");
        Ok(())
    }

    #[tokio::test]
    async fn server_matches_only_configured_uri_path() -> anyhow::Result<()> {
        let (addr, server) = spawn_websocket_server("/tunnel").await?;
        let (client, _) = connect_async(format!("ws://{}/tunnel?trace=1", addr)).await?;
        drop(client);
        drop(server.await??);

        for requested_path in ["/Tunnel", "/tunnel/nested", "/wrong?path=/tunnel"] {
            let (addr, server) = spawn_websocket_server("/tunnel").await?;
            let result = connect_async(format!("ws://{}{}", addr, requested_path)).await;
            match result {
                Ok(_) => panic!("expected HTTP 404 for {requested_path}"),
                Err(TungsteniteError::Http(response)) => {
                    assert_eq!(response.status().as_u16(), 404);
                    assert!(response
                        .body()
                        .as_ref()
                        .map(|body| body.is_empty())
                        .unwrap_or(true));
                }
                Err(other) => panic!("expected HTTP 404, got {other}"),
            }
            assert!(server.await?.is_err());
        }

        Ok(())
    }

    #[tokio::test]
    async fn client_returns_error_when_server_rejects_path() -> anyhow::Result<()> {
        let (addr, server) = spawn_websocket_server("/tunnel").await?;
        let transport = WebsocketTransport::new(&websocket_transport_config("/wrong"))?;
        let addr = AddrMaybeCached::new(&addr.to_string());

        let client = tokio::spawn(async move { transport.connect(&addr).await });
        let client_result = client.await;

        assert!(server.await?.is_err());
        match client_result {
            Ok(result) => assert!(result.is_err()),
            Err(error) => {
                panic!("WebSocket client panicked instead of returning an error: {error}")
            }
        }

        Ok(())
    }
}
