#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_files;
mod control_panel;
mod proxy;
mod tunnel;
mod updater;
mod warp_config;

use anyhow::Result;
use std::net::SocketAddr;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use control_panel::{Change, ControlPanel};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};
use tracing::{error, info};

struct ProxyArg(String);

async fn boot_warp_proxy() -> Result<SocketAddr> {
    let cfg = warp_config::load_or_register().await?;
    let tun = tunnel::WarpTunnel::start(cfg).await?;
    let addr = proxy::start_http_proxy(tun).await?;
    Ok(addr)
}

fn open_cpft_options_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("cpft-options") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
        return;
    }

    let proxy_arg = app.state::<ProxyArg>().0.clone();
    let mut builder = WebviewWindowBuilder::new(
        app,
        "cpft-options",
        WebviewUrl::App("cpft/options.html".into()),
    )
    .title("Control Panel for Twitter")
    .initialization_script(control_panel::options_init_script())
    .inner_size(740.0, 800.0)
    .resizable(true);

    // Must match main window's WebView2 additional_browser_args to share the same WebView2 environment
    #[cfg(windows)]
    {
        builder = builder.additional_browser_args(&proxy_arg);
    }

    if let Err(e) = builder.build() {
        error!("Failed to open Control Panel options window: {:#}", e);
    }
}

#[tauri::command]
// Async because creating a window inside a synchronous command deadlocks on Windows
async fn cpft_open_options(app: AppHandle) {
    open_cpft_options_window(&app);
}

fn main() {
    updater::cleanup_old_exe();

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

    let control_panel = ControlPanel::open(app_files::path_of("cpft_config.json"));
    let proxy_arg_for_window = proxy_arg.clone();

    tauri::Builder::default()
        .manage(control_panel)
        .manage(ProxyArg(proxy_arg))
        .invoke_handler(tauri::generate_handler![
            control_panel::cpft_page_config,
            control_panel::cpft_page_store,
            control_panel::cpft_settings_set,
            control_panel::cpft_storage_get,
            control_panel::cpft_storage_remove,
            control_panel::cpft_storage_set,
            cpft_open_options,
        ])
        .setup(move |app| {
            // System tray menu (no ugly top menu bar on the window)
            let focus_i = MenuItem::with_id(app, "focus", "Abrir X", true, None::<&str>)?;
            let cpft_open_i = MenuItem::with_id(
                app,
                "cpft-open",
                "Control Panel (Ctrl+,)",
                true,
                None::<&str>,
            )?;
            let cpft_toggle_i = MenuItem::with_id(
                app,
                "cpft-toggle",
                "Ativar / Desativar Control Panel",
                true,
                None::<&str>,
            )?;
            let reload_i = MenuItem::with_id(app, "reload", "Recarregar X", true, None::<&str>)?;
            let update_label = format!("Verificar atualizações (v{})", env!("CARGO_PKG_VERSION"));
            let update_i = MenuItem::with_id(app, "check-update", &update_label, true, None::<&str>)?;
            let quit_i = MenuItem::with_id(app, "quit", "Sair", true, None::<&str>)?;
            let tray_menu = Menu::with_items(
                app,
                &[&focus_i, &cpft_open_i, &cpft_toggle_i, &reload_i, &update_i, &quit_i],
            )?;

            let mut tray_builder = TrayIconBuilder::new()
                .menu(&tray_menu)
                .tooltip("X (Cloudflare WARP)")
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "focus" => {
                        if let Some(win) = app.get_webview_window("main") {
                            let _ = win.show();
                            let _ = win.unminimize();
                            let _ = win.set_focus();
                        }
                    }
                    "cpft-open" => open_cpft_options_window(app),
                    "cpft-toggle" => {
                        let panel = app.state::<ControlPanel>();
                        panel.change(app, Change::ToggleEnabled);
                        info!("Control Panel for Twitter enabled={}", panel.is_enabled());
                    }
                    "reload" => {
                        if let Some(win) = app.get_webview_window("main") {
                            let _ = win.eval("window.location.reload()");
                        }
                    }
                    "check-update" => {
                        updater::check_and_update(
                            app.clone(),
                            "twitter-rust",
                            "twitter-rust.exe",
                            "Twitter WARP",
                            env!("CARGO_PKG_VERSION"),
                        );
                    }
                    "quit" => {
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        if let Some(win) = tray.app_handle().get_webview_window("main") {
                            let _ = win.show();
                            let _ = win.unminimize();
                            let _ = win.set_focus();
                        }
                    }
                });

            if let Some(icon) = app.default_window_icon().cloned() {
                tray_builder = tray_builder.icon(icon);
            }
            let _tray = tray_builder.build(app)?;

            let url = WebviewUrl::External("https://x.com".parse().unwrap());
            let mut builder = WebviewWindowBuilder::new(app, "main", url)
                .title("X")
                .inner_size(1280.0, 860.0)
                .resizable(true)
                .initialization_script(control_panel::page_init_script());

            #[cfg(windows)]
            {
                builder = builder.additional_browser_args(&proxy_arg_for_window);
            }

            builder.build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
