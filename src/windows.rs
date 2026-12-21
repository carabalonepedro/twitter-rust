//! The app's two windows. Both reach the network through the WARP route, and
//! this is the only place that creates them, so neither can miss it.

use crate::control_panel;
use crate::route::Route;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Wry};
use tracing::error;

pub const X: &str = "main";
pub const OPTIONS: &str = "cpft-options";

/// Opens the X window. It starts on a bundled page that waits for the route
/// and then goes to X.
pub fn open_x(app: &AppHandle) -> tauri::Result<()> {
    builder(app, X, "index.html")
        .title("X")
        .inner_size(1280.0, 860.0)
        .initialization_script(control_panel::page_init_script())
        .build()?;
    Ok(())
}

pub fn show_x(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(X) {
        bring_forward(&window);
    }
}

pub fn reload_x(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(X) {
        let _ = window.reload();
    }
}

pub fn show_options(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(OPTIONS) {
        return bring_forward(&window);
    }
    // On Windows, creating a window inside an event handler or a synchronous
    // command deadlocks
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let window = builder(&app, OPTIONS, "cpft/options.html")
            .title("Control Panel for Twitter")
            .inner_size(740.0, 800.0)
            .initialization_script(control_panel::options_init_script())
            .build();
        if let Err(e) = window {
            error!("Could not open the options window: {:#}", e);
        }
    });
}

fn builder<'a>(
    app: &'a AppHandle,
    label: &str,
    page: &str,
) -> WebviewWindowBuilder<'a, Wry, AppHandle> {
    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App(page.into()));
    // WebView2 also requires all windows of an app to have the same arguments
    #[cfg(windows)]
    let builder = builder.additional_browser_args(&format!(
        "--proxy-server={}",
        app.state::<Route>().proxy_url()
    ));
    builder
}

fn bring_forward(window: &WebviewWindow) {
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
}
