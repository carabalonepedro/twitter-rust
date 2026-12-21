#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app_files;
mod control_panel;
mod identity;
mod proxy;
mod route;
mod tunnel;
mod updater;
mod windows;

use anyhow::{Context, Result};
use control_panel::{Change, ControlPanel};
use route::{Route, Status};
use std::time::Duration;
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, State};
use tracing::info;

#[tauri::command]
fn cpft_open_options(app: AppHandle) {
    windows::show_options(&app);
}

#[tauri::command]
fn route_status(route: State<'_, Route>) -> Status {
    route.status()
}

fn main() -> Result<()> {
    updater::cleanup_old_exe();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "twitter_rust=info".into()),
        )
        .init();

    // The route runs here for as long as the app does
    let runtime = tokio::runtime::Runtime::new()?;
    let route = runtime.block_on(Route::start())?;

    if std::env::args().any(|a| a == "--test-warp") {
        return runtime.block_on(test_route(&route));
    }

    info!("Opening windows behind {}", route.proxy_url());
    tauri::Builder::default()
        .manage(ControlPanel::open(app_files::path_of("cpft_config.json")))
        .manage(route)
        .invoke_handler(tauri::generate_handler![
            control_panel::cpft_page_config,
            control_panel::cpft_page_store,
            control_panel::cpft_settings_set,
            control_panel::cpft_storage_get,
            control_panel::cpft_storage_remove,
            control_panel::cpft_storage_set,
            cpft_open_options,
            route_status,
        ])
        .setup(|app| {
            add_tray(app.handle())?;
            windows::open_x(app.handle())?;
            Ok(())
        })
        .run(tauri::generate_context!())?;
    Ok(())
}

fn add_tray(app: &AppHandle) -> tauri::Result<()> {
    let update_label = format!("Verificar atualizações (v{})", env!("CARGO_PKG_VERSION"));
    let item = |id, label| MenuItem::with_id(app, id, label, true, None::<&str>);
    let menu = Menu::with_items(
        app,
        &[
            &item("focus", "Abrir X")?,
            &item("cpft-open", "Control Panel (Ctrl+,)")?,
            &item("cpft-toggle", "Ativar / Desativar Control Panel")?,
            &item("reload", "Recarregar X")?,
            &item("check-update", &update_label)?,
            &item("quit", "Sair")?,
        ],
    )?;

    let mut tray = TrayIconBuilder::new()
        .menu(&menu)
        .tooltip("X (Cloudflare WARP)")
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "focus" => windows::show_x(app),
            "cpft-open" => windows::show_options(app),
            "cpft-toggle" => {
                let panel = app.state::<ControlPanel>();
                panel.change(app, Change::ToggleEnabled);
                info!("Control Panel for Twitter enabled={}", panel.is_enabled());
            }
            "reload" => windows::reload_x(app),
            "check-update" => updater::check_and_update(
                app.clone(),
                "twitter-rust",
                "twitter-rust.exe",
                "Twitter WARP",
                env!("CARGO_PKG_VERSION"),
            ),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                windows::show_x(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

/// `twitter-rust --test-warp`: checks the route without opening a window.
async fn test_route(route: &Route) -> Result<()> {
    println!("Proxy listening at {}", route.proxy_url());
    tokio::time::timeout(Duration::from_secs(60), route.ready())
        .await
        .context("WARP did not connect within a minute")?;

    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(route.proxy_url())?)
        .timeout(Duration::from_secs(15))
        .build()?;

    println!("Checking Cloudflare trace via WARP tunnel...");
    let trace = client
        .get("https://cloudflare.com/cdn-cgi/trace")
        .send()
        .await?
        .text()
        .await?;
    for line in trace.lines() {
        if ["ip=", "warp=", "loc="].iter().any(|key| line.starts_with(key)) {
            println!("  {}", line);
        }
    }

    println!("Checking https://x.com reachability via WARP tunnel...");
    let response = client
        .get("https://x.com")
        .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
        .send()
        .await?;
    println!("  https://x.com -> HTTP {}", response.status());
    Ok(())
}
