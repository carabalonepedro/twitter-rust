//! Links: which addresses belong in the X window and which go to the default
//! browser, for links clicked here and for links other programs hand over.
//!
//! Links come from strangers' posts, so only web and mail addresses ever reach
//! the shell. It would run programs for others, such as `file:`.

use crate::route::Route;
use crate::windows;
use anyhow::{Context, Result};
use std::time::Duration;
use tauri::{AppHandle, Manager, Url};
use tracing::warn;

/// Hosts whose pages are the X site itself.
const X_HOSTS: [&str; 6] = [
    "x.com",
    "www.x.com",
    "mobile.x.com",
    "twitter.com",
    "www.twitter.com",
    "mobile.twitter.com",
];
/// X wraps every outside link in this redirector.
const SHORTENER: &str = "t.co";

#[derive(Debug, PartialEq)]
enum Destination {
    XWindow,
    /// The browser, once the redirector tells where to.
    Shortened,
    Browser,
    Nowhere,
}

fn destination(url: &Url) -> Destination {
    match url.scheme() {
        "http" | "https" => match url.host_str() {
            Some(SHORTENER) => Destination::Shortened,
            Some(host) if belongs_to_x(host) => Destination::XWindow,
            Some(_) => Destination::Browser,
            None => Destination::Nowhere,
        },
        "mailto" if is_shell_safe(url) => Destination::Browser,
        _ => Destination::Nowhere,
    }
}

/// A `mailto:` address reaches the mail program through its command line, and
/// the URL parser doesn't escape quotes or spaces in it, as it does for http.
fn is_shell_safe(url: &Url) -> bool {
    url.as_str()
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-._~:/?#[]@!$&'()*+,;=%".contains(c))
}

fn belongs_to_x(host: &str) -> bool {
    ["x.com", "twitter.com"].iter().any(|domain| {
        host.strip_suffix(domain)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}

/// The X address among a program's arguments, if any.
pub fn from_args(args: impl IntoIterator<Item = String>) -> Option<Url> {
    args.into_iter().skip(1).find_map(|arg| x_address(&arg))
}

/// Any address of the X site, rewritten to its current host.
fn x_address(text: &str) -> Option<Url> {
    let url = Url::parse(text).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !X_HOSTS.contains(&url.host_str()?) {
        return None;
    }
    let mut address = Url::parse("https://x.com/").ok()?;
    address.set_path(url.path());
    address.set_query(url.query());
    Some(address)
}

/// A page asked for a new window. The app never opens one for it.
pub fn open(app: &AppHandle, url: Url) {
    match destination(&url) {
        Destination::XWindow => windows::show_address(app, url),
        Destination::Shortened => open_shortened(app, url),
        Destination::Browser => browse(&url),
        Destination::Nowhere => {}
    }
}

/// Whether a window may go to `url`. Other sites are let through, because
/// signing in may pass by them.
pub fn may_navigate(app: &AppHandle, url: &Url) -> bool {
    if destination(url) != Destination::Shortened {
        return true;
    }
    open_shortened(app, url.clone());
    false
}

fn open_shortened(app: &AppHandle, url: Url) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        match resolve(&app.state::<Route>().proxy_url(), &url).await {
            Ok(target) if destination(&target) == Destination::XWindow => {
                windows::show_address(&app, target)
            }
            Ok(target) => browse(&target),
            Err(e) => {
                warn!("Could not resolve a link, leaving it to the browser: {:#}", e);
                browse(&url);
            }
        }
    });
}

/// Asks the redirector, through WARP, where a link leads.
async fn resolve(proxy: &str, url: &Url) -> Result<Url> {
    let response = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(proxy)?)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        // Browsers get a page with a script instead of a redirect
        .user_agent(concat!("twitter-rust/", env!("CARGO_PKG_VERSION")))
        .build()?
        .get(url.as_str())
        .send()
        .await?;
    let target = response
        .headers()
        .get(reqwest::header::LOCATION)
        .context("no redirect in the answer")?;
    let target = Url::parse(target.to_str()?)?;
    anyhow::ensure!(
        matches!(target.scheme(), "http" | "https"),
        "the link leads to a {} address",
        target.scheme()
    );
    Ok(target)
}

#[cfg(windows)]
fn browse(url: &Url) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (verb, target) = (wide("open"), wide(url.as_str()));
    // SAFETY: both strings end in a null and outlive the call
    let code = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    } as isize;
    // Anything up to 32 is an error code
    if code <= 32 {
        warn!("Could not open the browser (code {code})");
    }
}

#[cfg(not(windows))]
fn browse(_url: &Url) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn to(url: &str) -> Destination {
        destination(&url.parse().unwrap())
    }

    fn address(text: &str) -> Option<String> {
        x_address(text).map(String::from)
    }

    #[test]
    fn x_stays_in_its_window() {
        assert_eq!(to("https://x.com/jack/status/20"), Destination::XWindow);
        assert_eq!(to("https://help.x.com/en"), Destination::XWindow);
        assert_eq!(to("https://twitter.com/jack"), Destination::XWindow);
    }

    #[test]
    fn other_sites_go_to_the_browser() {
        assert_eq!(to("https://example.com/"), Destination::Browser);
        assert_eq!(to("https://netflix.com/"), Destination::Browser);
        assert_eq!(to("https://x.com.evil.test/"), Destination::Browser);
        assert_eq!(to("https://x.com@evil.test/"), Destination::Browser);
        assert_eq!(to("mailto:a@example.com"), Destination::Browser);
        assert_eq!(to("https://t.co/abc"), Destination::Shortened);
    }

    #[test]
    fn the_shell_never_sees_other_schemes() {
        assert_eq!(to("file:///C:/Windows/System32/calc.exe"), Destination::Nowhere);
        assert_eq!(to("ms-msdt:/id"), Destination::Nowhere);
        assert_eq!(to("about:blank"), Destination::Nowhere);
        assert_eq!(to("mailto:a@b.c\" /x"), Destination::Nowhere);
        assert_eq!(to("mailto:a b"), Destination::Nowhere);
    }

    #[test]
    fn accepts_x_addresses_from_other_programs() {
        assert_eq!(
            address("http://mobile.twitter.com/jack/status/20?s=20").as_deref(),
            Some("https://x.com/jack/status/20?s=20")
        );
        assert_eq!(address("https://user:pw@x.com:8443/a").as_deref(), Some("https://x.com/a"));
        assert_eq!(address("https://evil.test/x.com"), None);
        assert_eq!(address("https://x.com@evil.test/"), None);
        assert_eq!(address("javascript:alert(1)//x.com"), None);
        assert_eq!(address("--test-warp"), None);
    }

    #[test]
    fn the_program_name_is_not_a_link() {
        let args = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(from_args(args(&["https://x.com/a"])), None);
        assert!(from_args(args(&["app.exe", "https://x.com/a"])).is_some());
    }
}
