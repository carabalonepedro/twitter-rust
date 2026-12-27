fn main() {
    // Every command needs a permission in capabilities/, including local ones.
    let commands = &[
        "cpft_open_options",
        "cpft_page_config",
        "cpft_page_store",
        "cpft_settings_set",
        "cpft_storage_get",
        "cpft_storage_remove",
        "cpft_storage_set",
        "route_status",
        "start_address",
    ];
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(commands)),
    )
    .expect("failed to run tauri-build");
}
