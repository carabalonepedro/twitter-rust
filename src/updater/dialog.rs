//! System message boxes. They block, so each one gets a thread that may.

#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_ICONERROR, MB_ICONINFORMATION, MB_ICONQUESTION, MB_OK, MB_YESNO,
};

pub async fn info(title: &'static str, text: String) {
    #[cfg(windows)]
    show(title, text, MB_OK | MB_ICONINFORMATION).await;
    #[cfg(not(windows))]
    tracing::info!("{title}: {text}");
}

pub async fn error(title: &'static str, text: String) {
    #[cfg(windows)]
    show(title, text, MB_OK | MB_ICONERROR).await;
    #[cfg(not(windows))]
    tracing::error!("{title}: {text}");
}

/// Returns whether the user said yes.
pub async fn ask(title: &'static str, text: String) -> bool {
    #[cfg(windows)]
    return show(title, text, MB_YESNO | MB_ICONQUESTION).await == IDYES;
    #[cfg(not(windows))]
    {
        tracing::info!("{title}: {text}");
        false
    }
}

#[cfg(windows)]
async fn show(title: &'static str, text: String, style: u32) -> i32 {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (title, text) = (wide(title), wide(&text));
    tauri::async_runtime::spawn_blocking(move || {
        // SAFETY: both strings end in a null and outlive the call
        unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), style) }
    })
    .await
    .unwrap_or_default()
}
