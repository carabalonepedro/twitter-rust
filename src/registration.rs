//! Tells Windows where this app is, so that other programs (WhatsApp Lite) can
//! hand X links to it: `twitter-rust.exe <address>`.
//!
//! It uses "App Paths", the per-user list of programs by name. Unlike a URL
//! protocol, web pages can't start the app through it.

use std::path::Path;
use tracing::warn;

const APP_PATHS: &str =
    r"Software\Microsoft\Windows\CurrentVersion\App Paths\twitter-rust.exe";

/// Runs on every start, because the executable may have been moved.
/// Development builds stay out, or links would open them later.
pub fn register() {
    if cfg!(debug_assertions) {
        return;
    }
    let result = std::env::current_exe().and_then(|exe| write(APP_PATHS, &exe));
    if let Err(e) = result {
        warn!("Other programs won't find this app: {}", e);
    }
}

/// Sets the default value of a key under `HKEY_CURRENT_USER`, creating it.
#[cfg(windows)]
fn write(key: &str, exe: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};

    let key: Vec<u16> = key.encode_utf16().chain([0]).collect();
    let value: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: the strings end in a null and outlive the call, and the size is
    // that of `value` in bytes
    let code = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            std::ptr::null(),
            REG_SZ,
            value.as_ptr().cast(),
            (value.len() * 2) as u32,
        )
    };
    match code {
        0 => Ok(()),
        code => Err(std::io::Error::from_raw_os_error(code as i32)),
    }
}

#[cfg(not(windows))]
fn write(_key: &str, _exe: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn creates_the_key_and_replaces_the_path() {
        let key = format!(r"Software\twitter-rust-test-{}", std::process::id());
        write(&key, Path::new(r"C:\old\app.exe")).unwrap();
        write(&key, Path::new(r"D:\X Rust\app.exe")).unwrap();

        let full = format!(r"HKCU\{key}");
        let read = Command::new("reg").args(["query", &full, "/ve"]).output().unwrap();
        Command::new("reg").args(["delete", &full, "/f"]).output().unwrap();
        assert!(String::from_utf8_lossy(&read.stdout).contains(r"D:\X Rust\app.exe"));
    }
}
