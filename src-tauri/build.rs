fn main() {
    let attributes = tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&[
            "get_device_config",
            "sidecar_status",
            "sidecar_version",
            "check_sidecar_update",
            "check_app_update",
            "install_app_update",
            "get_shortcuts",
            "save_shortcuts",
            "autostart_enabled",
            "set_autostart",
            "create_desktop_shortcut",
            "save_device_config",
            "restart_sidecar",
            "show_main_window",
            "main_ready",
            "set_window_theme",
            "hide_float_window",
        ]),
    );
    tauri_build::try_build(attributes).expect("failed to run tauri-build");
}
