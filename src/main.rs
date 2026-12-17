#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod proxy;
mod tunnel;
mod warp_config;

use anyhow::Result;
use std::net::SocketAddr;
use tauri::{WebviewUrl, WebviewWindowBuilder};
use tracing::{error, info};

async fn boot_warp_proxy() -> Result<SocketAddr> {
    let cfg = warp_config::load_or_register().await?;
    let tun = tunnel::WarpTunnel::start(cfg).await?;
    let addr = proxy::start_http_proxy(tun).await?;
    Ok(addr)
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "twitter_rust=info".into()),
        )
        .init();

    // CLI self-test mode: `cargo run -- --test-warp`
    if std::env::args().any(|a| a == "--test-warp") {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async {
            let proxy_addr = boot_warp_proxy().await.expect("failed to boot WARP proxy");
            let proxy_url = format!("http://{}", proxy_addr);
            println!("Proxy ready at {}", proxy_url);

            let client = reqwest::Client::builder()
                .proxy(reqwest::Proxy::all(&proxy_url).unwrap())
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .unwrap();

            println!("Checking Cloudflare trace via WARP tunnel...");
            let trace = client
                .get("https://cloudflare.com/cdn-cgi/trace")
                .send()
                .await
                .expect("trace request failed")
                .text()
                .await
                .unwrap();
            for line in trace.lines() {
                if line.starts_with("ip=") || line.starts_with("warp=") || line.starts_with("loc=")
                {
                    println!("  {}", line);
                }
            }

            println!("Checking https://x.com reachability via WARP tunnel...");
            let resp = client
                .get("https://x.com")
                .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
                .send()
                .await
                .expect("x.com request failed");
            println!("  https://x.com -> HTTP {}", resp.status());
        });
        return;
    }

    let rt = tokio::runtime::Runtime::new().expect("failed to create tokio runtime");
    let proxy_addr = match rt.block_on(boot_warp_proxy()) {
        Ok(addr) => addr,
        Err(e) => {
            error!("Failed to start Cloudflare WARP tunnel: {:#}", e);
            panic!("Failed to start Cloudflare WARP tunnel: {:#}", e);
        }
    };

    // Keep the tokio runtime alive for the entire lifetime of the Tauri app
    let _rt_guard = rt;
    let proxy_arg = format!("--proxy-server=http://{}", proxy_addr);
    info!("Launching Tauri WebView2 with {}", proxy_arg);

    tauri::Builder::default()
        .setup(move |app| {
            let url = WebviewUrl::External("https://x.com".parse().unwrap());
            let mut builder = WebviewWindowBuilder::new(app, "main", url)
                .title("Twitter / X (Cloudflare WARP)")
                .inner_size(1280.0, 860.0)
                .resizable(true);

            #[cfg(windows)]
            {
                builder = builder.additional_browser_args(&proxy_arg);
            }

            builder.build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
