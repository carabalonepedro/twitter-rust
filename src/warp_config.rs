use anyhow::{anyhow, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use boringtun::x25519::{PublicKey, StaticSecret};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use tracing::info;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WarpConfig {
    pub private_key: String,
    pub peer_public_key: String,
    pub endpoint: String,
    pub local_ipv4: String,
    pub client_id: String,
}

impl WarpConfig {
    pub fn private_secret(&self) -> Result<StaticSecret> {
        let bytes = B64
            .decode(self.private_key.trim())
            .context("invalid private_key base64")?;
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| anyhow!("private_key must be 32 bytes"))?;
        Ok(StaticSecret::from(arr))
    }

    pub fn peer_public(&self) -> Result<PublicKey> {
        let bytes = B64
            .decode(self.peer_public_key.trim())
            .context("invalid peer_public_key base64")?;
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| anyhow!("peer_public_key must be 32 bytes"))?;
        Ok(PublicKey::from(arr))
    }

    pub fn reserved_bytes(&self) -> [u8; 3] {
        if let Ok(bytes) = B64.decode(self.client_id.trim()) {
            if bytes.len() >= 3 {
                return [bytes[0], bytes[1], bytes[2]];
            }
        }
        [0, 0, 0]
    }

    pub fn local_ip(&self) -> Result<Ipv4Addr> {
        let ip_str = self.local_ipv4.split('/').next().unwrap_or("172.16.0.2");
        ip_str.parse::<Ipv4Addr>().context("invalid local_ipv4")
    }

    pub fn endpoint_addr(&self) -> Result<SocketAddr> {
        if let Ok(mut addr) = self.endpoint.parse::<SocketAddr>() {
            if addr.port() == 0 {
                addr.set_port(2408);
            }
            return Ok(addr);
        }
        // Fallback default Cloudflare WARP IPv4 endpoint
        Ok("162.159.192.1:2408".parse()?)
    }
}

#[derive(Deserialize)]
struct RegResponse {
    config: RegConfig,
}

#[derive(Deserialize)]
struct RegConfig {
    client_id: String,
    peers: Vec<RegPeer>,
    interface: RegInterface,
}

#[derive(Deserialize)]
struct RegPeer {
    public_key: String,
    endpoint: RegEndpoint,
}

#[derive(Deserialize)]
struct RegEndpoint {
    v4: String,
}

#[derive(Deserialize)]
struct RegInterface {
    addresses: RegAddresses,
}

#[derive(Deserialize)]
struct RegAddresses {
    v4: String,
}

fn config_path() -> Result<PathBuf> {
    if let Some(proj) = ProjectDirs::from("dev", "pedro", "twitter-rust") {
        let dir = proj.config_dir();
        fs::create_dir_all(dir)?;
        return Ok(dir.join("warp_config.json"));
    }
    Ok(PathBuf::from("warp_config.json"))
}

pub async fn load_or_register() -> Result<WarpConfig> {
    let path = config_path()?;
    if path.exists() {
        let raw = fs::read_to_string(&path)?;
        if let Ok(cfg) = serde_json::from_str::<WarpConfig>(&raw) {
            info!("Loaded cached WARP config from {:?}", path);
            return Ok(cfg);
        }
    }

    info!("Registering new Cloudflare WARP account...");
    let cfg = register_new().await?;
    let json = serde_json::to_string_pretty(&cfg)?;
    fs::write(&path, json)?;
    info!("Saved WARP config to {:?}", path);
    Ok(cfg)
}

async fn register_new() -> Result<WarpConfig> {
    let secret = StaticSecret::random_from_rng(rand::rngs::OsRng);
    let public = PublicKey::from(&secret);

    let private_b64 = B64.encode(secret.to_bytes());
    let public_b64 = B64.encode(public.as_bytes());

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()?;

    let body = serde_json::json!({
        "key": public_b64,
        "install_id": "",
        "fcm_token": "",
        "tos": "2026-01-01T00:00:00.000Z",
        "model": "PC",
        "serial_number": "",
        "locale": "en_US"
    });

    let resp = client
        .post("https://api.cloudflareclient.com/v0a2158/reg")
        .header("User-Agent", "okhttp/3.12.1")
        .header("CF-Client-Version", "a-6.10-2158")
        .json(&body)
        .send()
        .await
        .context("failed to reach Cloudflare WARP registration API")?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(anyhow!("WARP registration failed ({}): {}", status, text));
    }

    let reg: RegResponse = resp
        .json()
        .await
        .context("failed to parse WARP registration response")?;

    let peer = reg
        .config
        .peers
        .first()
        .ok_or_else(|| anyhow!("no peer returned by WARP API"))?;

    let mut endpoint = peer.endpoint.v4.clone();
    if endpoint.ends_with(":0") {
        endpoint = endpoint.trim_end_matches(":0").to_string() + ":2408";
    }

    Ok(WarpConfig {
        private_key: private_b64,
        peer_public_key: peer.public_key.clone(),
        endpoint,
        local_ipv4: reg.config.interface.addresses.v4,
        client_id: reg.config.client_id,
    })
}
