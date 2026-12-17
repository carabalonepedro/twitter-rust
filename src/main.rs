#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod cpft;
mod proxy;
mod tunnel;
mod warp_config;

use anyhow::Result;
use std::net::SocketAddr;
use tauri::menu::{Menu, MenuItem, Submenu};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use tracing::{error, info};

async fn boot_warp_proxy() -> Result<SocketAddr> {
    let cfg = warp_config::load_or_register().await?;
    let tun = tunnel::WarpTunnel::start(cfg).await?;
    let addr = proxy::start_http_proxy(tun).await?;
    Ok(addr)
}

fn open_cpft_options(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("cpft-options") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
        return;
    }

    let _ = WebviewWindowBuilder::new(
        app,
        "cpft-options",
        WebviewUrl::App("cpft/options.html".into()),
    )
    .title("Control Panel for Twitter - Configurações")
    .inner_size(740.0, 800.0)
    .resizable(true)
    .build();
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

    let cpft_state = cpft::CpftState::load();
    let initial_cpft_config = cpft_state.snapshot();

    tauri::Builder::default()
        .manage(cpft_state)
        .invoke_handler(tauri::generate_handler![
            cpft::cpft_storage_get,
            cpft::cpft_storage_set,
            cpft::cpft_storage_remove,
        ])
        .setup(move |app| {
            let cpft_open_i = MenuItem::with_id(
                app,
                "cpft-open",
                "Configurações do Control Panel...",
                true,
                Some("CmdOrCtrl+,"),
            )?;
            let cpft_toggle_i = MenuItem::with_id(
                app,
                "cpft-toggle",
                "Ativar / Desativar Control Panel",
                true,
                None::<&str>,
            )?;
            let cpft_menu = Submenu::with_items(
                app,
                "Control Panel",
                true,
                &[&cpft_open_i, &cpft_toggle_i],
            )?;

            let reload_i = MenuItem::with_id(app, "nav-reload", "Recarregar X", true, Some("F5"))?;
            let home_i = MenuItem::with_id(app, "nav-home", "Página Inicial", true, None::<&str>)?;
            let nav_menu = Submenu::with_items(app, "Navegação", true, &[&home_i, &reload_i])?;

            let menu = Menu::with_items(app, &[&cpft_menu, &nav_menu])?;
            app.set_menu(menu)?;

            app.on_menu_event(|app, event| match event.id.as_ref() {
                "cpft-open" => open_cpft_options(app),
                "cpft-toggle" => {
                    let state = app.state::<cpft::CpftState>();
                    let enabled = state.toggle_enabled(app);
                    info!("Control Panel for Twitter enabled={}", enabled);
                }
                "nav-reload" => {
                    if let Some(win) = app.get_webview_window("main") {
                        let _ = win.eval("window.location.reload()");
                    }
                }
                "nav-home" => {
                    if let Some(win) = app.get_webview_window("main") {
                        let _ = win.eval("window.location.href = 'https://x.com/home'");
                    }
                }
                _ => {}
            });

            let init_script = cpft::build_init_script(&initial_cpft_config);
            let url = WebviewUrl::External("https://x.com".parse().unwrap());
            let mut builder = WebviewWindowBuilder::new(app, "main", url)
                .title("Twitter / X (Cloudflare WARP + Control Panel)")
                .inner_size(1280.0, 860.0)
                .resizable(true)
                .initialization_script(&init_script);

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
