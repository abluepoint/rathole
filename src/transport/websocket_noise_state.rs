use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use curve25519_dalek::montgomery::MontgomeryPoint;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use snowstorm::Builder;

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};

const STATE_VERSION: u32 = 1;
const SERVER_IDENTITY_FILE: &str = "server-identity.toml";
const SERVER_CLIENTS_FILE: &str = "server-clients.toml";
const CLIENT_IDENTITY_FILE: &str = "client-identity.toml";
const CLIENT_PIN_FILE: &str = "client-server-pin.toml";
const LOCK_FILE: &str = ".websocket-noise.lock";

#[derive(Clone, PartialEq, Eq)]
pub struct Identity {
    pub private_key: [u8; 32],
    pub public_key: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerPin {
    pub public_key: [u8; 32],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityFile {
    version: u32,
    private_key: String,
    public_key: String,
    fingerprint: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClientEntry {
    public_key: String,
    fingerprint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    alias: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryFile {
    version: u32,
    clients: Vec<ClientEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PinFile {
    version: u32,
    public_key: String,
    fingerprint: String,
}

#[derive(Debug)]
pub struct StateStore {
    dir: PathBuf,
    _lock: File,
}

impl StateStore {
    pub fn open(dir: &Path) -> Result<Self> {
        if !dir.exists() {
            fs::create_dir_all(dir)
                .with_context(|| format!("failed to create state directory {}", dir.display()))?;
            #[cfg(unix)]
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        Self::validate_dir(dir)?;

        let lock_path = dir.join(LOCK_FILE);
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        #[cfg(unix)]
        options.mode(0o600);
        let lock = options
            .open(&lock_path)
            .with_context(|| "failed to open state lock")?;
        Self::validate_file(&lock_path)?;
        lock.try_lock_exclusive()
            .map_err(|_| anyhow!("state directory is already locked by another process"))?;

        Ok(Self {
            dir: dir.to_path_buf(),
            _lock: lock,
        })
    }

    pub fn load_or_create_server_identity(&self) -> Result<Identity> {
        let identity_path = self.dir.join(SERVER_IDENTITY_FILE);
        let registry_path = self.dir.join(SERVER_CLIENTS_FILE);
        match (identity_path.exists(), registry_path.exists()) {
            (true, false) => bail!("server identity exists but client registry is missing"),
            (true, true) => self.read_identity(&identity_path),
            (false, true) => {
                self.read_registry()?;
                self.create_identity(&identity_path)
            }
            (false, false) => {
                let identity = self.create_identity(&identity_path)?;
                self.write_toml(
                    &registry_path,
                    &RegistryFile {
                        version: STATE_VERSION,
                        clients: Vec::new(),
                    },
                )?;
                Ok(identity)
            }
        }
    }

    #[cfg(feature = "p2p")]
    pub fn load_or_create_peer_identity(&self) -> Result<Identity> {
        if self.dir.join(CLIENT_PIN_FILE).try_exists()?
            && !self.dir.join(CLIENT_IDENTITY_FILE).try_exists()?
        {
            bail!("paired identity is missing, restore it or rotate the P2P key");
        }
        self.load_or_create_client_identity()
    }

    pub fn load_or_create_client_identity(&self) -> Result<Identity> {
        let identity_path = self.dir.join(CLIENT_IDENTITY_FILE);
        if identity_path.exists() {
            return self.read_identity(&identity_path);
        }

        let pin_path = self.dir.join(CLIENT_PIN_FILE);
        if pin_path.exists() {
            fs::remove_file(&pin_path)
                .with_context(|| "failed to invalidate server pin after client identity reset")?;
        }
        self.create_identity(&identity_path)
    }

    pub fn load_client_pin(&self) -> Result<Option<ServerPin>> {
        let path = self.dir.join(CLIENT_PIN_FILE);
        if !path.exists() {
            return Ok(None);
        }
        let pin: PinFile = self.read_toml(&path)?;
        Self::validate_version(pin.version)?;
        let public_key = Self::decode_key(&pin.public_key)?;
        Self::validate_fingerprint(&public_key, &pin.fingerprint)?;
        Ok(Some(ServerPin { public_key }))
    }

    pub fn save_client_pin(&self, public_key: &[u8]) -> Result<()> {
        let path = self.dir.join(CLIENT_PIN_FILE);
        if let Some(existing) = self.load_client_pin()? {
            if existing.public_key == public_key {
                return Ok(());
            }
            bail!("client server pin already contains a different key");
        }
        self.write_toml(
            &path,
            &PinFile {
                version: STATE_VERSION,
                public_key: base64::encode(public_key),
                fingerprint: Self::fingerprint(public_key),
            },
        )
    }

    pub fn register_client(&self, public_key: &[u8]) -> Result<()> {
        let mut registry = self.read_registry()?;
        if registry
            .clients
            .iter()
            .any(|entry| Self::decode_key(&entry.public_key).map_or(false, |key| key == public_key))
        {
            return Ok(());
        }
        registry.clients.push(ClientEntry {
            public_key: base64::encode(public_key),
            fingerprint: Self::fingerprint(public_key),
            alias: None,
        });
        self.write_toml(&self.dir.join(SERVER_CLIENTS_FILE), &registry)
    }

    pub fn is_client_registered(&self, public_key: &[u8]) -> Result<bool> {
        let registry = self.read_registry()?;
        Ok(registry.clients.iter().any(|entry| {
            Self::decode_key(&entry.public_key).map_or(false, |key| key == public_key)
        }))
    }

    fn create_identity(&self, path: &Path) -> Result<Identity> {
        let params = "Noise_XX_25519_ChaChaPoly_BLAKE2s".parse()?;
        let pair = Builder::new(params).generate_keypair()?;
        let identity = Identity {
            private_key: pair
                .private
                .try_into()
                .map_err(|_| anyhow!("generated invalid X25519 private key length"))?,
            public_key: pair
                .public
                .try_into()
                .map_err(|_| anyhow!("generated invalid X25519 public key length"))?,
        };
        self.write_toml(
            path,
            &IdentityFile {
                version: STATE_VERSION,
                private_key: base64::encode(&identity.private_key),
                public_key: base64::encode(&identity.public_key),
                fingerprint: Self::fingerprint(&identity.public_key),
            },
        )?;
        Ok(identity)
    }

    fn read_identity(&self, path: &Path) -> Result<Identity> {
        let file: IdentityFile = self.read_toml(path)?;
        Self::validate_version(file.version)?;
        let private_key = Self::decode_key(&file.private_key)?;
        let public_key = Self::decode_key(&file.public_key)?;
        Self::validate_fingerprint(&public_key, &file.fingerprint)?;
        if MontgomeryPoint::mul_base_clamped(private_key).to_bytes() != public_key {
            bail!("state identity private and public keys are inconsistent");
        }
        Ok(Identity {
            private_key,
            public_key,
        })
    }

    fn read_registry(&self) -> Result<RegistryFile> {
        let path = self.dir.join(SERVER_CLIENTS_FILE);
        let registry: RegistryFile = self.read_toml(&path)?;
        Self::validate_version(registry.version)?;
        for client in &registry.clients {
            let public_key = Self::decode_key(&client.public_key)?;
            Self::validate_fingerprint(&public_key, &client.fingerprint)?;
        }
        Ok(registry)
    }

    fn read_toml<T: for<'de> Deserialize<'de>>(&self, path: &Path) -> Result<T> {
        Self::validate_file(path)?;
        let text = fs::read_to_string(path)
            .with_context(|| format!("failed to read state file {}", path.display()))?;
        toml::from_str(&text)
            .with_context(|| format!("failed to parse state file {}", path.display()))
    }

    fn write_toml<T: Serialize>(&self, path: &Path, value: &T) -> Result<()> {
        let text = toml::to_string_pretty(value)?;
        let temp_path = self.dir.join(format!(
            ".{}.{}.tmp",
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("state"),
            rand::random::<u64>()
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&temp_path)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp_path, path)?;
        File::open(&self.dir)?.sync_all()?;
        Self::validate_file(path)
    }

    fn decode_key(value: &str) -> Result<[u8; 32]> {
        let key = base64::decode(value).with_context(|| "invalid base64 key in state")?;
        key.try_into()
            .map_err(|_| anyhow!("invalid X25519 key length in state"))
    }

    fn fingerprint(public_key: &[u8]) -> String {
        hex::encode(Sha256::digest(public_key))
    }

    fn validate_fingerprint(public_key: &[u8], fingerprint: &str) -> Result<()> {
        if Self::fingerprint(public_key) != fingerprint {
            bail!("state key fingerprint is inconsistent");
        }
        Ok(())
    }

    fn validate_version(version: u32) -> Result<()> {
        if version != STATE_VERSION {
            bail!("unsupported state version {version}");
        }
        Ok(())
    }

    #[cfg(unix)]
    fn validate_dir(path: &Path) -> Result<()> {
        let metadata = fs::metadata(path)?;
        if !metadata.is_dir() || metadata.permissions().mode() & 0o777 != 0o700 {
            bail!("state directory must have mode 0700");
        }
        if metadata.uid() != unsafe { libc::geteuid() } {
            bail!("state directory must be owned by the runtime user");
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn validate_dir(path: &Path) -> Result<()> {
        if !fs::metadata(path)?.is_dir() {
            bail!("state path is not a directory");
        }
        Ok(())
    }

    #[cfg(unix)]
    fn validate_file(path: &Path) -> Result<()> {
        let metadata = fs::metadata(path)?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o777 != 0o600 {
            bail!("state file must have mode 0600");
        }
        if metadata.uid() != unsafe { libc::geteuid() } {
            bail!("state file must be owned by the runtime user");
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn validate_file(path: &Path) -> Result<()> {
        if !fs::metadata(path)?.is_file() {
            bail!("state path is not a file");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    fn temp_state_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "rathole-websocket-noise-{name}-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ))
    }

    #[test]
    fn first_run_creates_stable_versioned_state_files_with_private_permissions() {
        let server_dir = temp_state_dir("server");
        let client_dir = temp_state_dir("client");

        let server = StateStore::open(&server_dir).unwrap();
        server.load_or_create_server_identity().unwrap();
        let client = StateStore::open(&client_dir).unwrap();
        client.load_or_create_client_identity().unwrap();

        for path in [
            server_dir.join("server-identity.toml"),
            server_dir.join("server-clients.toml"),
            client_dir.join("client-identity.toml"),
        ] {
            let text = fs::read_to_string(&path).unwrap();
            assert!(text.contains("version = 1"));
            #[cfg(unix)]
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        #[cfg(unix)]
        for dir in [&server_dir, &client_dir] {
            assert_eq!(
                fs::metadata(dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }

        fs::remove_dir_all(server_dir).unwrap();
        fs::remove_dir_all(client_dir).unwrap();
    }

    #[test]
    fn a_second_store_cannot_share_the_same_state_directory() {
        let dir = temp_state_dir("lock");
        let first = StateStore::open(&dir).unwrap();
        let second = StateStore::open(&dir);

        assert!(second.is_err());

        drop(first);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn unsafe_existing_directory_permissions_fail_closed() {
        let dir = temp_state_dir("unsafe-permissions");
        fs::create_dir_all(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();

        let result = StateStore::open(&dir);
        assert!(result.is_err());

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn deleting_client_identity_invalidates_the_old_server_pin() {
        let dir = temp_state_dir("client-rotation");
        let store = StateStore::open(&dir).unwrap();
        store.load_or_create_client_identity().unwrap();
        store.save_client_pin(&[7u8; 32]).unwrap();
        drop(store);

        fs::remove_file(dir.join(CLIENT_IDENTITY_FILE)).unwrap();
        let store = StateStore::open(&dir).unwrap();
        store.load_or_create_client_identity().unwrap();
        assert!(store.load_client_pin().unwrap().is_none());

        drop(store);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_server_registry_is_not_silently_recreated() {
        let dir = temp_state_dir("missing-registry");
        let store = StateStore::open(&dir).unwrap();
        store.load_or_create_server_identity().unwrap();
        drop(store);

        fs::remove_file(dir.join(SERVER_CLIENTS_FILE)).unwrap();
        let store = StateStore::open(&dir).unwrap();
        assert!(store.load_or_create_server_identity().is_err());

        drop(store);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn identity_with_mismatched_private_and_public_keys_fails_closed() {
        let dir = temp_state_dir("mismatched-identity");
        let store = StateStore::open(&dir).unwrap();
        store.load_or_create_client_identity().unwrap();
        drop(store);

        let path = dir.join(CLIENT_IDENTITY_FILE);
        let mut identity: IdentityFile =
            toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let mismatched_public_key = [0x5au8; 32];
        identity.public_key = base64::encode(mismatched_public_key);
        identity.fingerprint = StateStore::fingerprint(&mismatched_public_key);
        fs::write(&path, toml::to_string_pretty(&identity).unwrap()).unwrap();

        let store = StateStore::open(&dir).unwrap();
        assert!(store.load_or_create_client_identity().is_err());

        drop(store);
        fs::remove_dir_all(dir).unwrap();
    }
}
