//! The app's two windows. Both reach the network through the WARP route, and
//! this is the only place that creates them, so neither can miss it.

use crate::{control_panel, links};
use crate::route::Route;
use std::sync::{Mutex, PoisonError};
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder, Wry};
use tracing::error;

pub const X: &str = "main";
pub const OPTIONS: &str = "cpft-options";

/// Where the X window goes when it leaves the connecting page.
#[derive(Default)]
pub struct Start(Mutex<Stage>);

enum Stage {
    Connecting(Option<Url>),
    Left,
}

impl Default for Stage {
    fn default() -> Self {
        Stage::Connecting(None)
    }
}

impl Start {
    /// The connecting page is about to go to the address this returns.
    pub fn leave(&self) -> Url {
        let stage = std::mem::replace(&mut *self.lock(), Stage::Left);
        match stage {
            Stage::Connecting(Some(address)) => address,
            _ => Url::parse("https://x.com/").expect("a valid address"),
        }
    }

    /// Keeps `address` for when the connecting page leaves. Gives it back if
    /// that already happened.
    fn wait_with(&self, address: Url) -> Option<Url> {
        match &mut *self.lock() {
            Stage::Connecting(waiting) => {
                *waiting = Some(address);
                None
            }
            Stage::Left => Some(address),
        }
    }

    fn reset(&self, address: Option<Url>) {
        *self.lock() = Stage::Connecting(address);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Stage> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Opens the X window. It starts on a bundled page that waits for the route
/// and then goes to `address`, or to X's home.
pub fn open_x(app: &AppHandle, address: Option<Url>) -> tauri::Result<()> {
    app.state::<Start>().reset(address);
    builder(app, X, "index.html")
        .title("X")
        .inner_size(1280.0, 860.0)
        .initialization_script(control_panel::page_init_script())
        .build()?;
    Ok(())
}

pub fn show_x(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(X) {
        return bring_forward(&window);
    }
    reopen_x(app, None);
}

/// Shows an address of X in its window.
pub fn show_address(app: &AppHandle, address: Url) {
    let Some(window) = app.get_webview_window(X) else {
        return reopen_x(app, Some(address));
    };
    if let Some(address) = app.state::<Start>().wait_with(address) {
        if let Err(e) = window.navigate(address) {
            error!("Could not go to the link: {:#}", e);
        }
    }
    bring_forward(&window);
}

/// The X window was closed while the options window kept the app running.
fn reopen_x(app: &AppHandle, address: Option<Url>) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = open_x(&app, address) {
            error!("Could not open the X window: {:#}", e);
        }
    });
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
    let (navigating, opening) = (app.clone(), app.clone());
    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App(page.into()))
        .on_navigation(move |url| links::may_navigate(&navigating, url))
        .on_new_window(move |url, _features| {
            links::open(&opening, url);
            NewWindowResponse::Deny
        });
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

#[cfg(test)]
mod tests {
    use super::*;

    fn address(text: &str) -> Url {
        text.parse().unwrap()
    }

    #[test]
    fn starts_at_home_without_a_link() {
        assert_eq!(Start::default().leave().as_str(), "https://x.com/");
    }

    #[test]
    fn the_latest_link_waits_for_the_route() {
        let start = Start::default();
        assert_eq!(start.wait_with(address("https://x.com/a")), None);
        assert_eq!(start.wait_with(address("https://x.com/b")), None);
        assert_eq!(start.leave().as_str(), "https://x.com/b");
    }

    #[test]
    fn a_link_is_opened_at_once_after_connecting() {
        let start = Start::default();
        start.leave();
        let link = address("https://x.com/a");
        assert_eq!(start.wait_with(link.clone()), Some(link));
    }
}
