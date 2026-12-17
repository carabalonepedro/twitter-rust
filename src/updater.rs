use serde::Deserialize;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::AppHandle;

static CHECKING: AtomicBool = AtomicBool::new(false);

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

pub fn cleanup_old_exe() {
    if let Ok(exe) = std::env::current_exe() {
        let old = append_ext(&exe, "old");
        let _ = fs::remove_file(old);
        let new = append_ext(&exe, "new");
        let _ = fs::remove_file(new);
    }
}

fn append_ext(path: &PathBuf, ext: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(".");
    s.push(ext);
    PathBuf::from(s)
}

fn parse_semver(v: &str) -> (u32, u32, u32) {
    let clean = v.trim().trim_start_matches(['v', 'V']);
    let mut parts = clean.split('.');
    let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let patch = parts
        .next()
        .and_then(|s| s.split('-').next())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (major, minor, patch)
}

#[cfg(windows)]
fn msg_info(title: &str, body: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK};
    let t: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let b: Vec<u16> = body.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(std::ptr::null_mut(), b.as_ptr(), t.as_ptr(), MB_OK | MB_ICONINFORMATION);
    }
}

#[cfg(windows)]
fn msg_error(title: &str, body: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let t: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let b: Vec<u16> = body.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(std::ptr::null_mut(), b.as_ptr(), t.as_ptr(), MB_OK | MB_ICONERROR);
    }
}

#[cfg(windows)]
fn msg_ask_yes_no(title: &str, body: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_ICONQUESTION, MB_YESNO,
    };
    let t: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let b: Vec<u16> = body.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            b.as_ptr(),
            t.as_ptr(),
            MB_YESNO | MB_ICONQUESTION,
        ) == IDYES
    }
}

#[cfg(not(windows))]
fn msg_info(_title: &str, _body: &str) {}
#[cfg(not(windows))]
fn msg_error(_title: &str, _body: &str) {}
#[cfg(not(windows))]
fn msg_ask_yes_no(_title: &str, _body: &str) -> bool {
    false
}

pub fn check_and_update(
    app: AppHandle,
    repo: &'static str,
    asset_name: &'static str,
    app_title: &'static str,
    current_version: &'static str,
) {
    if CHECKING.swap(true, Ordering::SeqCst) {
        return;
    }

    tauri::async_runtime::spawn(async move {
        let res = run_update_flow(&app, repo, asset_name, app_title, current_version).await;
        CHECKING.store(false, Ordering::SeqCst);
        if let Err(err) = res {
            msg_error(
                &format!("{} - Atualização", app_title),
                &format!("Não foi possível verificar ou baixar atualização:\n\n{}", err),
            );
        }
    });
}

async fn run_update_flow(
    app: &AppHandle,
    repo: &str,
    asset_name: &str,
    app_title: &str,
    current_version: &str,
) -> Result<(), String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .user_agent(format!("{}/{}", repo, current_version))
        .build()
        .map_err(|e| e.to_string())?;

    let api_url = format!("https://api.github.com/repos/carabalonepedro/{}/releases/latest", repo);
    let resp = client
        .get(&api_url)
        .send()
        .await
        .map_err(|e| format!("Erro de rede ao consultar GitHub: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!("GitHub retornou HTTP {}", resp.status()));
    }

    let release: GitHubRelease = resp
        .json()
        .await
        .map_err(|e| format!("Erro ao ler resposta do GitHub: {}", e))?;

    let latest_ver = parse_semver(&release.tag_name);
    let current_ver = parse_semver(current_version);

    if latest_ver <= current_ver {
        msg_info(
            &format!("{} - Atualização", app_title),
            &format!(
                "Você já está na versão mais recente (v{}).",
                current_version
            ),
        );
        return Ok(());
    }

    let asset = release
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case(asset_name))
        .ok_or_else(|| {
            format!(
                "A release {} foi encontrada, mas o arquivo {} ainda não foi publicado.",
                release.tag_name, asset_name
            )
        })?;

    let confirmed = msg_ask_yes_no(
        &format!("{} - Nova versão disponível", app_title),
        &format!(
            "Nova versão {} disponível (atual: v{}).\n\nDeseja baixar e atualizar automaticamente agora?",
            release.tag_name, current_version
        ),
    );
    if !confirmed {
        return Ok(());
    }

    let bytes = client
        .get(&asset.browser_download_url)
        .send()
        .await
        .map_err(|e| format!("Erro ao baixar {}: {}", asset_name, e))?
        .error_for_status()
        .map_err(|e| format!("Falha HTTP no download: {}", e))?
        .bytes()
        .await
        .map_err(|e| format!("Erro ao ler arquivo baixado: {}", e))?;

    if bytes.len() < 512_000 || !bytes.starts_with(b"MZ") {
        return Err("O arquivo baixado não parece ser um executável Windows válido.".to_string());
    }

    let current_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let new_exe = append_ext(&current_exe, "new");
    let old_exe = append_ext(&current_exe, "old");

    fs::write(&new_exe, &bytes).map_err(|e| format!("Erro ao gravar novo executável: {}", e))?;
    let _ = fs::remove_file(&old_exe);

    if let Err(e) = fs::rename(&current_exe, &old_exe) {
        let _ = fs::remove_file(&new_exe);
        return Err(format!("Não foi possível substituir o executável atual: {}", e));
    }

    if let Err(e) = fs::rename(&new_exe, &current_exe) {
        let _ = fs::rename(&old_exe, &current_exe);
        return Err(format!("Erro ao ativar nova versão: {}", e));
    }

    let _ = Command::new(&current_exe).spawn();
    app.exit(0);
    Ok(())
}
