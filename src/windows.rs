//! The app's two windows. Both reach the network through the WARP route, and
//! this is the only place that creates them, so neither can miss it.

use crate::route::Route;
use crate::{control_panel, links};
use std::sync::{Mutex, PoisonError};
use tauri::webview::NewWindowResponse;
use tauri::{
    AppHandle, Manager, Url, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent, Wry,
};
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
    let win = builder(app, X, "index.html")
        .title("X")
        .inner_size(1280.0, 860.0)
        .initialization_script(control_panel::page_init_script())
        .build()?;
    let handle = win.clone();
    win.on_window_event(move |event| match event {
        WindowEvent::Focused(true) => {
            #[cfg(windows)]
            memory::prefer_normal(&handle);
        }
        WindowEvent::Focused(false) | WindowEvent::Resized(_)
            if handle.is_minimized().unwrap_or(false) || !handle.is_visible().unwrap_or(true) =>
        {
            #[cfg(windows)]
            memory::prefer_low(&handle);
        }
        WindowEvent::Resized(_) if handle.is_visible().unwrap_or(false) => {
            #[cfg(windows)]
            memory::prefer_normal(&handle);
        }
        _ => {}
    });
    #[cfg(windows)]
    memory::watch_renderer_exit(&win);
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
    bring_forward(&window);
    if let Some(address) = app.state::<Start>().wait_with(address) {
        if let Err(e) = window.navigate(address) {
            error!("Could not go to the link: {:#}", e);
        }
    }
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
        #[cfg(windows)]
        memory::prefer_normal(&window);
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
    let builder = builder.additional_browser_args(&browser_args(&app.state::<Route>().proxy_url()));
    builder
}

#[cfg(windows)]
fn browser_args(proxy_url: &str) -> String {
    format!(
        "--proxy-server={proxy_url} --js-flags=--max-old-space-size=512 --disk-cache-size=52428800 --media-cache-size=26214400"
    )
}

fn bring_forward(window: &WebviewWindow) {
    #[cfg(windows)]
    memory::prefer_normal(window);
    let _ = window.show();
    let _ = window.unminimize();
    let _ = window.set_focus();
}

#[cfg(windows)]
mod memory {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use tauri::WebviewWindow;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL,
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL,
        COREWEBVIEW2_PROCESS_FAILED_KIND, COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
    };
    use webview2_com::ProcessFailedEventHandler;
    use windows_core::Interface;

    const MAX_RELOADS: usize = 3;
    const RELOAD_WINDOW: Duration = Duration::from_secs(5 * 60);
    static RELOADS: Mutex<Vec<Instant>> = Mutex::new(Vec::new());

    pub fn prefer_low(win: &WebviewWindow) {
        apply(win, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
    }

    pub fn prefer_normal(win: &WebviewWindow) {
        apply(win, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL);
    }

    fn apply(win: &WebviewWindow, level: COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL) {
        let _ = win.with_webview(move |webview| unsafe {
            if let Ok(core) = webview.controller().CoreWebView2() {
                if let Ok(wv19) = core.cast::<ICoreWebView2_19>() {
                    let _ = wv19.SetMemoryUsageTargetLevel(level);
                }
            }
        });
    }

    /// Reloads X automatically if the renderer crashes or hits the JS heap cap,
    /// capped to avoid reload loops.
    pub fn watch_renderer_exit(win: &WebviewWindow) {
        let handle = win.clone();
        let _ = win.with_webview(move |webview| unsafe {
            if let Ok(core) = webview.controller().CoreWebView2() {
                let handler = ProcessFailedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                    args.ProcessFailedKind(&mut kind)?;
                    if kind != COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED {
                        return Ok(());
                    }
                    let mut recent = RELOADS.lock().unwrap_or_else(|e| e.into_inner());
                    recent.retain(|t| t.elapsed() < RELOAD_WINDOW);
                    if recent.len() < MAX_RELOADS {
                        recent.push(Instant::now());
                        drop(recent);
                        let _ = handle.reload();
                    }
                    Ok(())
                }));
                let _ = core.add_ProcessFailed(&handler, &mut 0);
            }
        });
    }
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
