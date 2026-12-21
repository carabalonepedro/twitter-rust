//! The WARP identity: the keys and addresses this installation uses to join
//! WARP. Everything is checked on load, so holders never see invalid values.

use crate::app_files;
use anyhow::{anyhow, bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use boringtun::x25519::{PublicKey, StaticSecret};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::Duration;
use tracing::{info, warn};

const DEFAULT_PORT: u16 = 2408;

/// Official WARP endpoints, tried in order after the one from registration.
const FALLBACK_ENDPOINTS: [([u8; 4], u16); 9] = [
    ([162, 159, 192, 1], 2408),
    ([162, 159, 192, 1], 4500),
    ([162, 159, 192, 1], 500),
    ([162, 159, 192, 1], 1701),
    ([162, 159, 193, 1], 2408),
    ([162, 159, 193, 1], 4500),
    ([162, 159, 193, 10], 2408),
    ([162, 159, 195, 1], 2408),
    ([162, 159, 195, 1], 4500),
];

#[derive(Clone)]
pub struct WarpIdentity {
    pub secret: [u8; 32],
    pub peer: PublicKey,
    /// Bytes WARP expects in the reserved field of every WireGuard packet.
    pub reserved: [u8; 3],
    pub local_ip: Ipv4Addr,
    /// Where to reach WARP, best first.
    pub endpoints: Vec<SocketAddr>,
}

/// The format of `warp_config.json`.
#[derive(Serialize, Deserialize)]
struct Stored {
    private_key: String,
    peer_public_key: String,
    endpoint: String,
    local_ipv4: String,
    client_id: String,
}

/// Loads this installation's identity, registering a new one if there is none
/// or if the stored one can't be used.
pub async fn load_or_register() -> Result<WarpIdentity> {
    load_or(&app_files::path_of("warp_config.json"), register()).await
}

async fn load_or(
    path: &Path,
    register: impl Future<Output = Result<Stored>>,
) -> Result<WarpIdentity> {
    if let Some(stored) = app_files::read_json::<Stored>(path) {
        match WarpIdentity::try_from(&stored) {
            Ok(identity) => return Ok(identity),
            Err(e) => {
                warn!("Stored WARP identity can't be used: {:#}", e);
                app_files::set_aside(path);
            }
        }
    }

    info!("Registering a new WARP identity...");
    let stored = register.await?;
    let identity = WarpIdentity::try_from(&stored)?;
    if let Err(e) = app_files::write_json(path, &stored) {
        warn!("WARP identity was not saved: {:#}", e);
    }
    Ok(identity)
}

impl TryFrom<&Stored> for WarpIdentity {
    type Error = anyhow::Error;

    fn try_from(stored: &Stored) -> Result<Self> {
        let reserved = B64
            .decode(stored.client_id.trim())
            .ok()
            .and_then(|id| id.first_chunk::<3>().copied())
            .unwrap_or_else(|| {
                warn!("WARP client id is not valid; using zeros");
                [0; 3]
            });
        let address = stored.local_ipv4.split('/').next().unwrap_or_default();
        Ok(Self {
            secret: decode_key(&stored.private_key).context("invalid private_key")?,
            peer: decode_key(&stored.peer_public_key)
                .context("invalid peer_public_key")?
                .into(),
            reserved,
            local_ip: address.parse().context("invalid local_ipv4")?,
            endpoints: endpoints(&stored.endpoint),
        })
    }
}

fn decode_key(text: &str) -> Result<[u8; 32]> {
    B64.decode(text.trim())?
        .try_into()
        .map_err(|_| anyhow!("must be 32 bytes"))
}

fn endpoints(registered: &str) -> Vec<SocketAddr> {
    let mut endpoints = Vec::with_capacity(FALLBACK_ENDPOINTS.len() + 1);
    if let Ok(mut endpoint) = registered.parse::<SocketAddr>() {
        // Registration answers with port 0
        if endpoint.port() == 0 {
            endpoint.set_port(DEFAULT_PORT);
        }
        endpoints.push(endpoint);
    }
    for fallback in FALLBACK_ENDPOINTS.map(SocketAddr::from) {
        if !endpoints.contains(&fallback) {
            endpoints.push(fallback);
        }
    }
    endpoints
}

#[derive(Deserialize)]
struct Registration {
    config: RegisteredConfig,
}

#[derive(Deserialize)]
struct RegisteredConfig {
    client_id: String,
    peers: Vec<RegisteredPeer>,
    interface: RegisteredInterface,
}

#[derive(Deserialize)]
struct RegisteredPeer {
    public_key: String,
    endpoint: V4,
}

#[derive(Deserialize)]
struct RegisteredInterface {
    addresses: V4,
}

#[derive(Deserialize)]
struct V4 {
    v4: String,
}

async fn register() -> Result<Stored> {
    let secret = StaticSecret::from(rand::random::<[u8; 32]>());
    let public = PublicKey::from(&secret);

    let response = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()?
        .post("https://api.cloudflareclient.com/v0a2158/reg")
        .header("User-Agent", "okhttp/3.12.1")
        .header("CF-Client-Version", "a-6.10-2158")
        .json(&serde_json::json!({
            "key": B64.encode(public.as_bytes()),
            "install_id": "",
            "fcm_token": "",
            "tos": "2026-01-01T00:00:00.000Z",
            "model": "PC",
            "serial_number": "",
            "locale": "en_US"
        }))
        .send()
        .await
        .context("failed to reach the WARP registration API")?;

    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        bail!("WARP registration failed ({}): {}", status, text);
    }
    let Registration { config } = response
        .json()
        .await
        .context("failed to parse the WARP registration")?;
    let peer = config
        .peers
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("WARP registration has no peer"))?;

    Ok(Stored {
        private_key: B64.encode(secret.to_bytes()),
        peer_public_key: peer.public_key,
        endpoint: peer.endpoint.v4,
        local_ipv4: config.interface.addresses.v4,
        client_id: config.client_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_files::testing::TempDir;

    fn stored(key: u8) -> Stored {
        Stored {
            private_key: B64.encode([key; 32]),
            peer_public_key: B64.encode([9; 32]),
            endpoint: "162.159.192.7:0".into(),
            local_ipv4: "172.16.0.2/32".into(),
            client_id: B64.encode([1, 2, 3]),
        }
    }

    async fn must_not_register() -> Result<Stored> {
        panic!("registered again")
    }

    #[tokio::test]
    async fn registers_once_then_loads() {
        let dir = TempDir::new();
        let path = dir.path().join("warp_config.json");
        load_or(&path, async { Ok(stored(1)) }).await.unwrap();
        let identity = load_or(&path, must_not_register()).await.unwrap();
        assert_eq!(identity.secret, [1; 32]);
        assert_eq!(identity.reserved, [1, 2, 3]);
        assert_eq!(identity.local_ip, Ipv4Addr::new(172, 16, 0, 2));
    }

    #[tokio::test]
    async fn an_unusable_identity_is_replaced_and_kept_aside() {
        let dir = TempDir::new();
        let path = dir.path().join("warp_config.json");
        let mut broken = stored(1);
        broken.private_key = "short".into();
        app_files::write_json(&path, &broken).unwrap();

        let identity = load_or(&path, async { Ok(stored(2)) }).await.unwrap();
        assert_eq!(identity.secret, [2; 32]);
        assert!(app_files::with_suffix(&path, "invalid").exists());
        load_or(&path, must_not_register()).await.unwrap();
    }

    #[tokio::test]
    async fn a_failed_registration_stores_nothing() {
        let dir = TempDir::new();
        let path = dir.path().join("warp_config.json");
        assert!(load_or(&path, async { bail!("offline") }).await.is_err());
        assert!(!path.exists());
    }

    #[test]
    fn the_registered_endpoint_comes_first_without_duplicates() {
        let all = endpoints("162.159.192.7:0");
        assert_eq!(all[0], "162.159.192.7:2408".parse().unwrap());
        assert_eq!(all.len(), 10);
        assert_eq!(endpoints("162.159.193.1:4500").len(), 9);
        assert_eq!(endpoints("not an address").len(), 9);
    }
}
