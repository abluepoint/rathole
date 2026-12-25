use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::{Debug, Formatter};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use tokio::fs;
use url::Url;

use crate::transport::{DEFAULT_KEEPALIVE_INTERVAL, DEFAULT_KEEPALIVE_SECS, DEFAULT_NODELAY};

/// Application-layer heartbeat interval in secs
const DEFAULT_HEARTBEAT_INTERVAL_SECS: u64 = 30;
const DEFAULT_HEARTBEAT_TIMEOUT_SECS: u64 = 40;

/// Client
const DEFAULT_CLIENT_RETRY_INTERVAL_SECS: u64 = 1;

/// String with Debug implementation that emits "MASKED"
/// Used to mask sensitive strings when logging
#[derive(Serialize, Deserialize, Default, PartialEq, Eq, Clone)]
pub struct MaskedString(String);

impl Debug for MaskedString {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::result::Result<(), std::fmt::Error> {
        f.write_str("MASKED")
    }
}

impl Deref for MaskedString {
    type Target = str;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl From<&str> for MaskedString {
    fn from(s: &str) -> MaskedString {
        MaskedString(String::from(s))
    }
}

#[derive(Debug, Serialize, Deserialize, Copy, Clone, PartialEq, Eq, Default)]
pub enum TransportType {
    #[default]
    #[serde(rename = "tcp")]
    Tcp,
    #[serde(rename = "tls")]
    Tls,
    #[serde(rename = "noise")]
    Noise,
    #[serde(rename = "websocket")]
    Websocket,
    #[serde(rename = "websocket-noise")]
    WebsocketNoise,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportRole {
    Client,
    Server,
}

#[derive(Clone, PartialEq, Eq)]
pub struct TransportRuntimeConfig {
    pub role: TransportRole,
    pub state_dir: PathBuf,
    pub default_token: MaskedString,
}

impl Debug for TransportRuntimeConfig {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransportRuntimeConfig")
            .field("role", &self.role)
            .field("state_dir", &self.state_dir)
            .field("default_token", &"MASKED")
            .finish()
    }
}

/// Per service config
/// All Option are optional in configuration but must be Some value in runtime
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct ClientServiceConfig {
    #[serde(rename = "type", default = "default_service_type")]
    pub service_type: ServiceType,
    #[serde(skip)]
    pub name: String,
    pub local_addr: String,
    #[serde(default)] // Default to false
    pub prefer_ipv6: bool,
    pub token: Option<MaskedString>,
    pub nodelay: Option<bool>,
    pub retry_interval: Option<u64>,
    #[cfg(feature = "p2p")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p2p: Option<crate::p2p::Settings>,
}

impl ClientServiceConfig {
    pub fn with_name(name: &str) -> ClientServiceConfig {
        ClientServiceConfig {
            name: name.to_string(),
            ..Default::default()
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Default)]
pub enum ServiceType {
    #[serde(rename = "tcp")]
    #[default]
    Tcp,
    #[serde(rename = "udp")]
    Udp,
}

fn default_service_type() -> ServiceType {
    Default::default()
}

/// Per service config
/// All Option are optional in configuration but must be Some value in runtime
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
#[serde(deny_unknown_fields)]
pub struct ServerServiceConfig {
    #[serde(rename = "type", default = "default_service_type")]
    pub service_type: ServiceType,
    #[serde(skip)]
    pub name: String,
    pub bind_addr: String,
    pub token: Option<MaskedString>,
    pub nodelay: Option<bool>,
}

impl ServerServiceConfig {
    pub fn with_name(name: &str) -> ServerServiceConfig {
        ServerServiceConfig {
            name: name.to_string(),
            ..Default::default()
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    pub hostname: Option<String>,
    pub trusted_root: Option<String>,
    pub pkcs12: Option<String>,
    pub pkcs12_password: Option<MaskedString>,
}

fn default_noise_pattern() -> String {
    String::from("Noise_NK_25519_ChaChaPoly_BLAKE2s")
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NoiseConfig {
    #[serde(default = "default_noise_pattern")]
    pub pattern: String,
    pub local_private_key: Option<MaskedString>,
    pub remote_public_key: Option<String>,
    // TODO: Maybe psk can be added
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WebsocketConfig {
    pub tls: bool,
    #[serde(default = "default_websocket_path")]
    pub path: String,
}

fn default_websocket_path() -> String {
    String::from("/")
}

fn default_nodelay() -> bool {
    DEFAULT_NODELAY
}

fn default_keepalive_secs() -> u64 {
    DEFAULT_KEEPALIVE_SECS
}

fn default_keepalive_interval() -> u64 {
    DEFAULT_KEEPALIVE_INTERVAL
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TcpConfig {
    #[serde(default = "default_nodelay")]
    pub nodelay: bool,
    #[serde(default = "default_keepalive_secs")]
    pub keepalive_secs: u64,
    #[serde(default = "default_keepalive_interval")]
    pub keepalive_interval: u64,
    pub proxy: Option<Url>,
}

impl Default for TcpConfig {
    fn default() -> Self {
        Self {
            nodelay: default_nodelay(),
            keepalive_secs: default_keepalive_secs(),
            keepalive_interval: default_keepalive_interval(),
            proxy: None,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, Clone, Default)]
#[serde(deny_unknown_fields)]
pub struct TransportConfig {
    #[serde(rename = "type")]
    pub transport_type: TransportType,
    #[serde(default)]
    pub tcp: TcpConfig,
    pub tls: Option<TlsConfig>,
    pub noise: Option<NoiseConfig>,
    pub websocket: Option<WebsocketConfig>,
    #[serde(skip)]
    pub runtime: Option<TransportRuntimeConfig>,
}

fn default_heartbeat_timeout() -> u64 {
    DEFAULT_HEARTBEAT_TIMEOUT_SECS
}

fn default_client_retry_interval() -> u64 {
    DEFAULT_CLIENT_RETRY_INTERVAL_SECS
}

#[derive(Debug, Serialize, Deserialize, Default, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub struct ClientConfig {
    pub remote_addr: String,
    pub default_token: Option<MaskedString>,
    pub prefer_ipv6: Option<bool>,
    pub services: HashMap<String, ClientServiceConfig>,
    #[serde(default)]
    pub transport: TransportConfig,
    #[serde(default = "default_heartbeat_timeout")]
    pub heartbeat_timeout: u64,
    #[serde(default = "default_client_retry_interval")]
    pub retry_interval: u64,
}

fn default_heartbeat_interval() -> u64 {
    DEFAULT_HEARTBEAT_INTERVAL_SECS
}

#[derive(Debug, Serialize, Deserialize, Default, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
    pub bind_addr: String,
    pub default_token: Option<MaskedString>,
    pub services: HashMap<String, ServerServiceConfig>,
    #[serde(default)]
    pub transport: TransportConfig,
    #[serde(default = "default_heartbeat_interval")]
    pub heartbeat_interval: u64,
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq, Clone)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub server: Option<ServerConfig>,
    pub client: Option<ClientConfig>,
}

impl Config {
    fn from_str(s: &str) -> Result<Config> {
        let mut config: Config = toml::from_str(s).with_context(|| "Failed to parse the config")?;

        if let Some(server) = config.server.as_mut() {
            Config::validate_server_config(server)?;
        }

        if let Some(client) = config.client.as_mut() {
            Config::validate_client_config(client)?;
        }

        if config.server.is_none() && config.client.is_none() {
            Err(anyhow!("Neither of `[server]` or `[client]` is defined"))
        } else {
            Ok(config)
        }
    }

    fn validate_server_config(server: &mut ServerConfig) -> Result<()> {
        Config::validate_websocket_noise_tokens(
            &server.transport,
            server.default_token.as_ref(),
            std::iter::empty(),
        )?;
        // Validate services
        for (name, s) in &mut server.services {
            s.name = name.clone();
            if s.token.is_none() {
                s.token = server.default_token.clone();
                if s.token.is_none() {
                    bail!("The token of service {} is not set", name);
                }
            }
        }

        Config::validate_websocket_noise_tokens(
            &server.transport,
            server.default_token.as_ref(),
            server
                .services
                .values()
                .filter_map(|service| service.token.as_ref()),
        )?;

        Config::validate_transport_config(&server.transport, true)?;

        Ok(())
    }

    fn validate_client_config(client: &mut ClientConfig) -> Result<()> {
        Config::validate_websocket_noise_tokens(
            &client.transport,
            client.default_token.as_ref(),
            std::iter::empty(),
        )?;
        #[cfg(feature = "p2p")]
        let mut keys = std::collections::HashSet::new();
        // Validate services
        for (name, s) in &mut client.services {
            s.name = name.clone();
            #[cfg(feature = "p2p")]
            if let Some(p2p) = &s.p2p {
                p2p.validate(
                    s,
                    client.transport.transport_type,
                    client.default_token.as_ref(),
                )?;
                if !keys.insert(p2p.key_id()) {
                    bail!("use a distinct P2P key for every service");
                }
                if p2p.visitor() {
                    s.retry_interval.get_or_insert(client.retry_interval);
                    continue;
                }
            }
            if s.token.is_none() {
                s.token = client.default_token.clone();
                if s.token.is_none() {
                    bail!("The token of service {} is not set", name);
                }
            }
            if s.retry_interval.is_none() {
                s.retry_interval = Some(client.retry_interval);
            }
        }

        Config::validate_websocket_noise_tokens(
            &client.transport,
            client.default_token.as_ref(),
            client
                .services
                .values()
                .filter_map(|service| service.token.as_ref()),
        )?;

        Config::validate_transport_config(&client.transport, false)?;

        Ok(())
    }

    fn validate_websocket_noise_tokens<'a>(
        transport: &TransportConfig,
        default_token: Option<&'a MaskedString>,
        mut service_tokens: impl Iterator<Item = &'a MaskedString>,
    ) -> Result<()> {
        if transport.transport_type != TransportType::WebsocketNoise {
            return Ok(());
        }

        let default_token =
            default_token.ok_or_else(|| anyhow!("websocket-noise requires default_token"))?;
        if default_token.as_bytes().len() < 32 {
            bail!("websocket-noise default_token must contain at least 32 UTF-8 bytes");
        }
        if service_tokens.any(|token| token != default_token) {
            bail!("websocket-noise service tokens must equal default_token");
        }
        Ok(())
    }

    fn validate_transport_config(config: &TransportConfig, is_server: bool) -> Result<()> {
        config
            .tcp
            .proxy
            .as_ref()
            .map_or(Ok(()), |u| match u.scheme() {
                "socks5" => Ok(()),
                "http" => Ok(()),
                _ => Err(anyhow!(format!("Unknown proxy scheme: {}", u.scheme()))),
            })?;
        match config.transport_type {
            TransportType::Tcp => Ok(()),
            TransportType::Tls => {
                let tls_config = config
                    .tls
                    .as_ref()
                    .ok_or_else(|| anyhow!("Missing TLS configuration"))?;
                if is_server {
                    tls_config
                        .pkcs12
                        .as_ref()
                        .and(tls_config.pkcs12_password.as_ref())
                        .ok_or_else(|| anyhow!("Missing `pkcs12` or `pkcs12_password`"))?;
                }
                Ok(())
            }
            TransportType::Noise => {
                // The check is done in transport
                Ok(())
            }
            TransportType::Websocket | TransportType::WebsocketNoise => {
                if let Some(websocket) = config.websocket.as_ref() {
                    if !websocket.path.starts_with('/') {
                        bail!("WebSocket path must start with `/`");
                    }
                    if websocket.path.contains("//") {
                        bail!("WebSocket path must not contain repeated `/`");
                    }
                    if websocket.path.contains('?') || websocket.path.contains('#') {
                        bail!("WebSocket path must not contain `?` or `#`");
                    }
                    let url = Url::parse(&format!("ws://localhost{}", websocket.path))
                        .map_err(|_| anyhow!("WebSocket path must be a valid URL path"))?;
                    if url.path() != websocket.path {
                        bail!("WebSocket path must be a valid URL path");
                    }
                } else if config.transport_type == TransportType::WebsocketNoise {
                    bail!("Missing websocket configuration for websocket-noise");
                }
                Ok(())
            }
        }
    }

    pub async fn from_file(path: &Path) -> Result<Config> {
        Self::from_file_with_state_dir(path, None).await
    }

    pub async fn from_file_with_state_dir(
        path: &Path,
        state_dir_override: Option<&Path>,
    ) -> Result<Config> {
        let s: String = fs::read_to_string(path)
            .await
            .with_context(|| format!("Failed to read the config {:?}", path))?;
        let mut config = Config::from_str(&s).with_context(|| {
            "Configuration is invalid. Please refer to the configuration specification."
        })?;
        let state_dir = Self::resolve_state_dir(path, state_dir_override)?;
        if let Some(server) = config.server.as_mut() {
            if server.transport.transport_type == TransportType::WebsocketNoise {
                server.transport.runtime = Some(TransportRuntimeConfig {
                    role: TransportRole::Server,
                    state_dir: state_dir.clone(),
                    default_token: server
                        .default_token
                        .clone()
                        .expect("validated default_token"),
                });
            }
        }
        if let Some(client) = config.client.as_mut() {
            #[cfg(feature = "p2p")]
            for peer in client.services.values_mut().filter_map(|s| s.p2p.as_mut()) {
                peer.state_dir = state_dir.join(peer.key_id());
            }
            if client.transport.transport_type == TransportType::WebsocketNoise {
                client.transport.runtime = Some(TransportRuntimeConfig {
                    role: TransportRole::Client,
                    state_dir,
                    default_token: client
                        .default_token
                        .clone()
                        .expect("validated default_token"),
                });
            }
        }
        Ok(config)
    }

    fn resolve_state_dir(path: &Path, state_dir_override: Option<&Path>) -> Result<PathBuf> {
        if let Some(path) = state_dir_override {
            return Ok(path.to_path_buf());
        }
        if let Some(path) = std::env::var_os("RATHOLE_STATE_DIR") {
            return Ok(PathBuf::from(path));
        }
        let config_path = if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()?.join(path)
        };
        Ok(config_path
            .parent()
            .ok_or_else(|| anyhow!("configuration file has no parent directory"))?
            .join("ids"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::PathBuf};

    use anyhow::Result;

    fn list_config_files<T: AsRef<Path>>(root: T) -> Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_file() {
                files.push(path);
            } else if path.is_dir() {
                files.append(&mut list_config_files(path)?);
            }
        }
        Ok(files)
    }

    fn get_all_example_config() -> Result<Vec<PathBuf>> {
        Ok(list_config_files("./examples")?
            .into_iter()
            .filter(|x| x.ends_with(".toml"))
            .collect())
    }

    #[test]
    fn test_example_config() -> Result<()> {
        let paths = get_all_example_config()?;
        for p in paths {
            let s = fs::read_to_string(p)?;
            Config::from_str(&s)?;
        }
        Ok(())
    }

    #[test]
    fn test_valid_config() -> Result<()> {
        let paths = list_config_files("tests/config_test/valid_config")?;
        for p in paths {
            let s = fs::read_to_string(p)?;
            Config::from_str(&s)?;
        }
        Ok(())
    }

    #[test]
    fn test_invalid_config() -> Result<()> {
        let paths = list_config_files("tests/config_test/invalid_config")?;
        for p in paths {
            let s = fs::read_to_string(p)?;
            assert!(Config::from_str(&s).is_err());
        }
        Ok(())
    }

    fn websocket_server_config(path: Option<&str>) -> String {
        let path = path
            .map(|value| format!("path = {:?}", value))
            .unwrap_or_default();
        format!(
            r#"
[server]
bind_addr = "127.0.0.1:2333"
default_token = "token"

[server.transport]
type = "websocket"

[server.transport.websocket]
tls = false
{path}

[server.services.test]
bind_addr = "127.0.0.1:2334"
"#
        )
    }

    fn websocket_noise_server_config(
        default_token: Option<&str>,
        service_token: Option<&str>,
    ) -> String {
        let default_token = default_token
            .map(|value| format!("default_token = {:?}", value))
            .unwrap_or_default();
        let service_token = service_token
            .map(|value| format!("token = {:?}", value))
            .unwrap_or_default();
        format!(
            r#"
[server]
bind_addr = "127.0.0.1:2333"
{default_token}

[server.transport]
type = "websocket-noise"

[server.transport.websocket]
tls = false
path = "/tunnel"

[server.services.test]
bind_addr = "127.0.0.1:2334"
{service_token}
"#
        )
    }

    #[test]
    fn websocket_noise_accepts_one_strong_shared_default_token() {
        let token = "0123456789abcdef0123456789abcdef";
        Config::from_str(&websocket_noise_server_config(Some(token), None)).unwrap();
    }

    #[test]
    fn websocket_noise_requires_a_default_token_of_at_least_32_utf8_bytes() {
        let missing = Config::from_str(&websocket_noise_server_config(None, None)).unwrap_err();
        assert!(missing.to_string().contains("default_token"));

        let short = Config::from_str(&websocket_noise_server_config(Some("short-token"), None))
            .unwrap_err();
        assert!(short.to_string().contains("32"));
    }

    #[test]
    fn websocket_noise_rejects_a_service_token_that_differs_from_default() {
        let token = "0123456789abcdef0123456789abcdef";
        let other = "fedcba9876543210fedcba9876543210";
        let error =
            Config::from_str(&websocket_noise_server_config(Some(token), Some(other))).unwrap_err();
        assert!(error.to_string().contains("must equal default_token"));
    }

    #[test]
    fn test_defaults_websocket_path_to_root() {
        let config = Config::from_str(&websocket_server_config(None)).unwrap();
        let websocket = config.server.unwrap().transport.websocket.unwrap();

        assert_eq!(websocket.path, "/");
    }

    #[test]
    fn test_accepts_custom_websocket_path() {
        let config = Config::from_str(&websocket_server_config(Some("/_tunnel/ws"))).unwrap();
        let websocket = config.server.unwrap().transport.websocket.unwrap();

        assert_eq!(websocket.path, "/_tunnel/ws");
    }

    #[test]
    fn test_rejects_relative_websocket_path() {
        let error = Config::from_str(&websocket_server_config(Some("tunnel")))
            .unwrap_err()
            .to_string();
        assert!(error.contains("WebSocket path must start with `/`"));
    }

    #[test]
    fn test_rejects_websocket_path_with_query_or_fragment() {
        for path in ["/tunnel?token=value", "/tunnel#fragment"] {
            let error = Config::from_str(&websocket_server_config(Some(path)))
                .unwrap_err()
                .to_string();
            assert!(error.contains("WebSocket path must not contain `?` or `#`"));
        }
    }

    #[test]
    fn test_rejects_websocket_path_with_repeated_slashes() {
        let error = Config::from_str(&websocket_server_config(Some("//tunnel")))
            .unwrap_err()
            .to_string();
        assert!(error.contains("WebSocket path must not contain repeated `/`"));
    }

    #[test]
    fn test_rejects_websocket_path_that_changes_when_used_in_url() {
        let error = Config::from_str(&websocket_server_config(Some("/invalid path")))
            .unwrap_err()
            .to_string();
        assert!(error.contains("WebSocket path must be a valid URL path"));
    }

    #[test]
    fn test_validate_server_config() -> Result<()> {
        let mut cfg = ServerConfig::default();

        cfg.services.insert(
            "foo1".into(),
            ServerServiceConfig {
                service_type: ServiceType::Tcp,
                name: "foo1".into(),
                bind_addr: "127.0.0.1:80".into(),
                token: None,
                ..Default::default()
            },
        );

        // Missing the token
        assert!(Config::validate_server_config(&mut cfg).is_err());

        // Use the default token
        cfg.default_token = Some("123".into());
        assert!(Config::validate_server_config(&mut cfg).is_ok());
        assert_eq!(
            cfg.services
                .get("foo1")
                .as_ref()
                .unwrap()
                .token
                .as_ref()
                .unwrap()
                .0,
            "123"
        );

        // The default token won't override the service token
        cfg.services.get_mut("foo1").unwrap().token = Some("4".into());
        assert!(Config::validate_server_config(&mut cfg).is_ok());
        assert_eq!(
            cfg.services
                .get("foo1")
                .as_ref()
                .unwrap()
                .token
                .as_ref()
                .unwrap()
                .0,
            "4"
        );
        Ok(())
    }

    #[cfg(feature = "p2p")]
    #[test]
    fn visitor_requires_a_private_loopback_listener_and_a_distinct_secret() {
        let key = "ab".repeat(32);
        let text = format!(
            r#"
            [client]
            remote_addr = "edge.example:9000"
            [client.services.web]
            local_addr = "127.0.0.1:9090"
            [client.services.web.p2p]
            role = "visitor"
            secret = "{key}"
        "#
        );
        let config = Config::from_str(&text).unwrap();
        assert!(!format!("{config:?}").contains(&key));
        for invalid in [
            text.replace("127.0.0.1", "0.0.0.0"),
            text.replace(&key, "short"),
            text.replace("local_addr", "type = 'udp'\nlocal_addr"),
            text.replace("visitor", "provider"),
            text.replace("local_addr", &format!("token = '{key}'\nlocal_addr")),
            text.replace(
                "remote_addr",
                &format!("default_token = '{key}'\nremote_addr"),
            )
            .replace("visitor", "provider"),
            format!("{text}mode = 'plain'"),
        ] {
            assert!(Config::from_str(&invalid).is_err());
        }
    }

    #[test]
    fn test_validate_client_config() -> Result<()> {
        let mut cfg = ClientConfig::default();

        cfg.services.insert(
            "foo1".into(),
            ClientServiceConfig {
                service_type: ServiceType::Tcp,
                name: "foo1".into(),
                local_addr: "127.0.0.1:80".into(),
                token: None,
                ..Default::default()
            },
        );

        // Missing the token
        assert!(Config::validate_client_config(&mut cfg).is_err());

        // Use the default token
        cfg.default_token = Some("123".into());
        assert!(Config::validate_client_config(&mut cfg).is_ok());
        assert_eq!(
            cfg.services
                .get("foo1")
                .as_ref()
                .unwrap()
                .token
                .as_ref()
                .unwrap()
                .0,
            "123"
        );

        // The default token won't override the service token
        cfg.services.get_mut("foo1").unwrap().token = Some("4".into());
        assert!(Config::validate_client_config(&mut cfg).is_ok());
        assert_eq!(
            cfg.services
                .get("foo1")
                .as_ref()
                .unwrap()
                .token
                .as_ref()
                .unwrap()
                .0,
            "4"
        );
        Ok(())
    }
}
