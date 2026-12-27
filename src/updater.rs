//! Updating the app from its GitHub releases: the steps, and what the user is
//! asked and told. [`release`] decides, [`install`] replaces the executable.

mod dialog;
mod install;
mod release;

use anyhow::{Context, Result};
use release::{Decision, Release};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tauri::AppHandle;
use tracing::warn;

const LATEST: &str = "https://api.github.com/repos/carabalonepedro/twitter-rust/releases/latest";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const TITLE: &str = "Twitter WARP - Atualização";

/// Removes what the previous update left behind.
pub fn clean_up() {
    if let Ok(exe) = std::env::current_exe() {
        install::clean_up(&exe);
    }
}

/// Looks for a newer version and offers it. Does nothing while a previous
/// check is still going on.
pub fn check(app: AppHandle) {
    static CHECKING: AtomicBool = AtomicBool::new(false);
    if CHECKING.swap(true, Ordering::SeqCst) {
        return;
    }
    tauri::async_runtime::spawn(async move {
        match update().await {
            Ok(Some(exe)) => restart(&app, exe),
            Ok(None) => {}
            Err(e) => {
                warn!("Update failed: {:#}", e);
                dialog::error(TITLE, format!("Não foi possível atualizar:\n\n{e:#}")).await;
            }
        }
        CHECKING.store(false, Ordering::SeqCst);
    });
}

/// Starts the new version in place of this one. The single instance lock goes
/// first, or the new version would find this one and exit. The lock belongs to
/// the main thread.
fn restart(app: &AppHandle, exe: PathBuf) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || {
        tauri_plugin_single_instance::destroy(&handle);
        match Command::new(&exe).spawn() {
            Ok(_) => handle.exit(0),
            Err(e) => {
                warn!("The new version did not start: {}", e);
                let text = format!("A nova versão foi instalada, mas não abriu:\n\n{e}");
                tauri::async_runtime::spawn(dialog::error(TITLE, text));
            }
        }
    });
}

/// Returns the executable to start if a new version was installed.
async fn update() -> Result<Option<PathBuf>> {
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .user_agent(concat!("twitter-rust/", env!("CARGO_PKG_VERSION")))
        .build()?;

    let latest = get(&client, LATEST).await.context("consulta ao GitHub")?;
    let latest: Release = serde_json::from_slice(&latest).context("resposta do GitHub")?;
    let update = match latest.decide(VERSION)? {
        Decision::UpToDate => {
            let message = format!("Você já está na versão mais recente (v{VERSION}).");
            dialog::info(TITLE, message).await;
            return Ok(None);
        }
        Decision::Update(update) => update,
    };

    let question = format!(
        "Nova versão {} disponível (atual: v{VERSION}).\n\nDeseja baixar e atualizar automaticamente agora?",
        update.version
    );
    if !dialog::ask(TITLE, question).await {
        return Ok(None);
    }

    let checksums = get(&client, &update.checksums_url)
        .await
        .context("download da soma de verificação")?;
    let program = get(&client, &update.program_url)
        .await
        .context("download da nova versão")?;
    release::verify(&program, &checksums)?;

    let exe = std::env::current_exe()?;
    install::replace(&exe, &program)?;
    Ok(Some(exe))
}

async fn get(client: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let response = client.get(url).send().await?.error_for_status()?;
    Ok(response.bytes().await?.into())
}
