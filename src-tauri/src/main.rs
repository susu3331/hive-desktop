#![cfg_attr(windows, windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::str::FromStr;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_autostart::ManagerExt as AutostartExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_updater::UpdaterExt;

#[derive(Default)]
struct SidecarState {
    child: Mutex<Option<Child>>,
}

#[derive(Clone, Serialize, Deserialize)]
struct DeviceConfig {
    server: String,
    token: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct ShortcutConfig {
    #[serde(default = "default_main_shortcut")]
    main: String,
    #[serde(default = "default_float_shortcut")]
    float: String,
    #[serde(default = "default_true")]
    main_enabled: bool,
    #[serde(default = "default_true")]
    float_enabled: bool,
}

fn default_true() -> bool {
    true
}

fn default_main_shortcut() -> String {
    "Ctrl+Shift+H".to_string()
}

fn default_float_shortcut() -> String {
    "Ctrl+Shift+Space".to_string()
}

impl Default for ShortcutConfig {
    fn default() -> Self {
        Self {
            main: default_main_shortcut(),
            float: default_float_shortcut(),
            main_enabled: true,
            float_enabled: true,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct SidecarManifest {
    version: String,
    url: String,
    #[serde(default)]
    sha256: String,
    #[serde(default)]
    notes: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct SidecarUpdateResult {
    updated: bool,
    version: String,
    notes: String,
    message: String,
}

#[derive(Clone, Serialize)]
struct AppUpdateInfo {
    available: bool,
    current: String,
    version: String,
    notes: String,
}

impl Default for DeviceConfig {
    fn default() -> Self {
        Self {
            server: "http://60.204.204.95".to_string(),
            token: String::new(),
        }
    }
}

fn config_path(app: &AppHandle) -> PathBuf {
    app.path()
        .app_config_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("device.json")
}

fn shortcuts_path(app: &AppHandle) -> PathBuf {
    app.path()
        .app_config_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("shortcuts.json")
}

fn read_shortcuts(app: &AppHandle) -> ShortcutConfig {
    fs::read_to_string(shortcuts_path(app))
        .ok()
        .and_then(|raw| serde_json::from_str::<ShortcutConfig>(&raw).ok())
        .unwrap_or_default()
}

fn write_shortcuts(app: &AppHandle, cfg: &ShortcutConfig) -> Result<(), String> {
    let path = shortcuts_path(app);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(
        path,
        serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())
}

fn shortcut_matches(shortcut: &Shortcut, value: &str) -> bool {
    let v = value.trim();
    if v.is_empty() {
        return false;
    }
    match Shortcut::from_str(v) {
        Ok(parsed) => parsed.to_string().eq_ignore_ascii_case(&shortcut.to_string()),
        Err(_) => false,
    }
}

fn apply_shortcuts(app: &AppHandle, cfg: &ShortcutConfig) -> Result<(), String> {
    let gs = app.global_shortcut();
    let _ = gs.unregister_all();
    if cfg.main_enabled && !cfg.main.trim().is_empty() {
        let shortcut = cfg.main.trim().to_string();
        gs.register(shortcut.as_str())
            .map_err(|e| format!("打开会话窗口快捷键无效: {e}"))?;
    }
    if cfg.float_enabled && !cfg.float.trim().is_empty() {
        let shortcut = cfg.float.trim().to_string();
        gs.register(shortcut.as_str())
            .map_err(|e| format!("开关悬浮窗快捷键无效: {e}"))?;
    }
    Ok(())
}

fn sidecar_update_dir(app: &AppHandle) -> PathBuf {
    app.path()
        .app_data_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("sidecar")
}

fn sidecar_version_path(app: &AppHandle) -> PathBuf {
    sidecar_update_dir(app).join("version.txt")
}

fn read_sidecar_version(app: &AppHandle) -> String {
    fs::read_to_string(sidecar_version_path(app))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn write_sidecar_version(app: &AppHandle, version: &str) -> Result<(), String> {
    let path = sidecar_version_path(app);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(path, version.trim()).map_err(|e| e.to_string())
}

fn version_parts(value: &str) -> Vec<u32> {
    value
        .split('.')
        .map(|part| {
            part.trim_matches(|c: char| !c.is_ascii_digit())
                .parse::<u32>()
                .unwrap_or(0)
        })
        .collect()
}

fn is_newer_version(remote: &str, local: &str) -> bool {
    if local.trim().is_empty() {
        return true;
    }
    let a = version_parts(remote);
    let b = version_parts(local);
    let n = a.len().max(b.len());
    for i in 0..n {
        let av = *a.get(i).unwrap_or(&0);
        let bv = *b.get(i).unwrap_or(&0);
        if av != bv {
            return av > bv;
        }
    }
    false
}

fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn run_powershell(script: &str) -> Result<String, String> {
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-Command", script]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("\u{542f}\u{52a8} PowerShell \u{5931}\u{8d25}: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            "PowerShell \u{6267}\u{884c}\u{5931}\u{8d25}".to_string()
        } else {
            err
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn read_device_config(app: &AppHandle) -> DeviceConfig {
    let mut cfg = fs::read_to_string(config_path(app))
        .ok()
        .and_then(|raw| serde_json::from_str::<DeviceConfig>(&raw).ok())
        .unwrap_or_default();
    if cfg.server.trim().is_empty() {
        cfg.server = DeviceConfig::default().server;
    }
    if let Ok(v) = std::env::var("HIVE_SERVER") {
        if !v.trim().is_empty() {
            cfg.server = v;
        }
    }
    if let Ok(v) = std::env::var("HIVE_DEVICE_TOKEN") {
        if !v.trim().is_empty() {
            cfg.token = v;
        }
    }
    cfg.server = cfg.server.trim().trim_end_matches('/').to_string();
    cfg.token = cfg.token.trim().to_string();
    cfg
}

fn find_sidecar(app: &AppHandle) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(dir) = app.path().app_data_dir() {
        candidates.push(dir.join("sidecar").join("device_agent.exe"));
    }
    if let Ok(dir) = app.path().resource_dir() {
        candidates.push(dir.join("sidecar").join("device_agent.exe"));
        candidates.push(dir.join("sidecar").join("device_agent.py"));
        candidates.push(dir.join("device_agent.exe"));
        candidates.push(dir.join("device_agent.py"));
    }
    if let Ok(dir) = std::env::current_dir() {
        candidates.push(dir.join("desktop").join("sidecar").join("dist").join("device_agent.exe"));
        candidates.push(dir.join("sidecar").join("dist").join("device_agent.exe"));
        candidates.push(dir.join("resources").join("sidecar").join("device_agent.exe"));
        candidates.push(dir.join("desktop").join("sidecar").join("device_agent.py"));
        candidates.push(dir.join("sidecar").join("device_agent.py"));
        candidates.push(dir.join("..").join("sidecar").join("device_agent.py"));
        candidates.push(dir.join("..").join("..").join("desktop").join("sidecar").join("device_agent.py"));
    }
    candidates.into_iter().find(|p| p.exists())
}

fn stop_sidecar(state: &SidecarState) {
    let mut guard = state.child.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(mut child) = guard.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn start_sidecar(app: &AppHandle, state: &SidecarState, cfg: &DeviceConfig) -> Result<(), String> {
    if cfg.token.trim().is_empty() {
        return Ok(());
    }
    let mut guard = state.child.lock().map_err(|e| e.to_string())?;
    if guard.is_some() {
        return Ok(());
    }
    let script = find_sidecar(app).ok_or_else(|| "\u{627e}\u{4e0d}\u{5230} device_agent.py / device_agent.exe".to_string())?;
    let is_python = script
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.eq_ignore_ascii_case("py"))
        .unwrap_or(false);
    let mut cmd = if is_python {
        let python = std::env::var("HIVE_PYTHON").unwrap_or_else(|_| {
            if cfg!(windows) { "python".to_string() } else { "python3".to_string() }
        });
        let mut c = Command::new(python);
        c.arg("-u").arg(&script);
        c
    } else {
        Command::new(&script)
    };
    cmd.env("HIVE_SERVER", &cfg.server)
        .env("HIVE_DEVICE_TOKEN", &cfg.token)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let child = cmd.spawn().map_err(|e| format!("\u{542f}\u{52a8} sidecar \u{5931}\u{8d25}: {e}"))?;
    *guard = Some(child);
    Ok(())
}

fn check_sidecar_update_inner(app: &AppHandle, silent: bool) -> Result<SidecarUpdateResult, String> {
    let cfg = read_device_config(app);
    let base = cfg.server.trim_end_matches('/');
    let manifest_url = format!("{}/desktop/sidecar.json", base);
    let fetch_script = format!(
        "[Console]::OutputEncoding=[Text.Encoding]::UTF8; $ProgressPreference='SilentlyContinue'; \
         (Invoke-WebRequest -UseBasicParsing -Uri {} -TimeoutSec 15).Content",
        ps_quote(&manifest_url)
    );
    let raw = run_powershell(&fetch_script)
        .map_err(|e| format!("\u{83b7}\u{53d6}\u{66f4}\u{65b0}\u{6e05}\u{5355}\u{5931}\u{8d25}: {e}"))?;
    let manifest: SidecarManifest = serde_json::from_str(&raw)
        .map_err(|e| format!("\u{66f4}\u{65b0}\u{6e05}\u{5355}\u{683c}\u{5f0f}\u{9519}\u{8bef}: {e}"))?;
    let current = read_sidecar_version(app);
    if !is_newer_version(&manifest.version, &current) {
        return Ok(SidecarUpdateResult {
            updated: false,
            version: if current.is_empty() { manifest.version } else { current },
            notes: manifest.notes,
            message: "sidecar \u{5df2}\u{662f}\u{6700}\u{65b0}\u{7248}\u{672c}".to_string(),
        });
    }
    if manifest.url.trim().is_empty() {
        return Err("\u{66f4}\u{65b0}\u{6e05}\u{5355}\u{7f3a}\u{5c11} url".to_string());
    }
    let download_url = if manifest.url.starts_with("http://") || manifest.url.starts_with("https://") {
        manifest.url.trim().to_string()
    } else {
        format!("{}/{}", base, manifest.url.trim().trim_start_matches('/'))
    };
    let dir = sidecar_update_dir(app);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let target = dir.join("device_agent.exe");
    let temp = dir.join("device_agent.exe.download");
    let _ = fs::remove_file(&temp);
    let download_script = format!(
        "$ProgressPreference='SilentlyContinue'; \
         Invoke-WebRequest -UseBasicParsing -Uri {} -OutFile {} -TimeoutSec 120",
        ps_quote(&download_url),
        ps_quote(&temp.to_string_lossy())
    );
    run_powershell(&download_script)
        .map_err(|e| format!("\u{4e0b}\u{8f7d} sidecar \u{5931}\u{8d25}: {e}"))?;
    if !manifest.sha256.trim().is_empty() {
        let hash_script = format!(
            "(Get-FileHash -Algorithm SHA256 -LiteralPath {}).Hash.ToLower()",
            ps_quote(&temp.to_string_lossy())
        );
        let got = run_powershell(&hash_script)
            .map_err(|e| format!("\u{6821}\u{9a8c} sidecar \u{5931}\u{8d25}: {e}"))?;
        if !got.trim().eq_ignore_ascii_case(manifest.sha256.trim()) {
            let _ = fs::remove_file(&temp);
            return Err("\u{4e0b}\u{8f7d}\u{7684} sidecar \u{6821}\u{9a8c}\u{503c}\u{4e0d}\u{5339}\u{914d}".to_string());
        }
    }
    stop_sidecar(app.state::<SidecarState>().inner());
    let backup = dir.join("device_agent.exe.bak");
    let _ = fs::remove_file(&backup);
    if target.exists() {
        let _ = fs::rename(&target, &backup);
    }
    fs::rename(&temp, &target).map_err(|e| format!("\u{66ff}\u{6362} sidecar \u{5931}\u{8d25}: {e}"))?;
    write_sidecar_version(app, &manifest.version)?;
    let latest = read_device_config(app);
    if !latest.token.is_empty() {
        let _ = start_sidecar(app, app.state::<SidecarState>().inner(), &latest);
    }
    if !silent {
        let _ = app
            .notification()
            .builder()
            .title("Hive")
            .body(format!("sidecar \u{5df2}\u{66f4}\u{65b0}\u{5230} v{}", manifest.version))
            .show();
    }
    let version = manifest.version.clone();
    Ok(SidecarUpdateResult {
        updated: true,
        version: version.clone(),
        notes: manifest.notes,
        message: format!("sidecar \u{5df2}\u{66f4}\u{65b0}\u{5230} v{}", version),
    })
}

#[tauri::command]
fn get_device_config(app: AppHandle) -> DeviceConfig {
    read_device_config(&app)
}

#[tauri::command]
fn get_shortcuts(app: AppHandle) -> ShortcutConfig {
    read_shortcuts(&app)
}

#[tauri::command]
fn save_shortcuts(app: AppHandle, cfg: ShortcutConfig) -> Result<ShortcutConfig, String> {
    let next = ShortcutConfig {
        main: cfg.main.trim().to_string(),
        float: cfg.float.trim().to_string(),
        main_enabled: cfg.main_enabled,
        float_enabled: cfg.float_enabled,
    };
    if next.main_enabled && next.float_enabled && !next.main.is_empty() && next.main == next.float {
        return Err("两个快捷键不能相同".to_string());
    }
    let old = read_shortcuts(&app);
    if let Err(e) = apply_shortcuts(&app, &next) {
        let _ = apply_shortcuts(&app, &old);
        return Err(e);
    }
    if let Err(e) = write_shortcuts(&app, &next) {
        let _ = apply_shortcuts(&app, &old);
        return Err(e);
    }
    Ok(next)
}

#[tauri::command]
fn sidecar_status(state: State<SidecarState>) -> bool {
    let mut guard = match state.child.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    if let Some(child) = guard.as_mut() {
        if child.try_wait().ok().flatten().is_some() {
            *guard = None;
            return false;
        }
        return true;
    }
    false
}

#[tauri::command]
fn save_device_config(
    app: AppHandle,
    state: State<SidecarState>,
    server: String,
    token: String,
) -> Result<DeviceConfig, String> {
    let mut cfg = DeviceConfig {
        server: server.trim().trim_end_matches('/').to_string(),
        token: token.trim().to_string(),
    };
    if cfg.server.is_empty() {
        cfg.server = DeviceConfig::default().server;
    }
    if cfg.token.is_empty() {
        return Err("\u{8bbe}\u{5907} Token \u{4e0d}\u{80fd}\u{4e3a}\u{7a7a}".to_string());
    }
    let path = config_path(&app);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(
        &path,
        serde_json::to_string_pretty(&cfg).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    stop_sidecar(state.inner());
    start_sidecar(&app, state.inner(), &cfg)?;
    Ok(cfg)
}

#[tauri::command]
fn restart_sidecar(app: AppHandle, state: State<SidecarState>) -> Result<bool, String> {
    let cfg = read_device_config(&app);
    stop_sidecar(state.inner());
    start_sidecar(&app, state.inner(), &cfg)?;
    Ok(true)
}

#[tauri::command]
fn sidecar_version(app: AppHandle) -> String {
    read_sidecar_version(&app)
}

#[tauri::command]
fn check_sidecar_update(app: AppHandle, silent: Option<bool>) -> Result<SidecarUpdateResult, String> {
    check_sidecar_update_inner(&app, silent.unwrap_or(false))
}

#[tauri::command]
fn autostart_enabled(app: AppHandle) -> Result<bool, String> {
    app.autolaunch().is_enabled().map_err(|e| e.to_string())
}

#[tauri::command]
fn set_autostart(app: AppHandle, enabled: bool) -> Result<bool, String> {
    let manager = app.autolaunch();
    if enabled {
        manager.enable().map_err(|e| e.to_string())?;
    } else {
        manager.disable().map_err(|e| e.to_string())?;
    }
    manager.is_enabled().map_err(|e| e.to_string())
}

#[tauri::command]
fn create_desktop_shortcut() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe_path = exe.to_string_lossy().to_string();
    let workdir = exe
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let script = format!(
        r##"$ws = New-Object -ComObject WScript.Shell
$desktop = [Environment]::GetFolderPath('Desktop')
$path = Join-Path $desktop 'Hive.lnk'
$lnk = $ws.CreateShortcut($path)
$lnk.TargetPath = {}
$lnk.WorkingDirectory = {}
$lnk.IconLocation = {}
$lnk.Description = 'Hive AI Workspace'
$lnk.Save()
$path"##,
        ps_quote(&exe_path),
        ps_quote(&workdir),
        ps_quote(&format!("{},0", exe_path))
    );
    run_powershell(&script)
}

#[tauri::command]
async fn check_app_update(app: AppHandle) -> Result<AppUpdateInfo, String> {
    let current = app.package_info().version.to_string();
    let updater = app.updater().map_err(|e| e.to_string())?;
    let update = updater.check().await.map_err(|e| e.to_string())?;
    if let Some(update) = update {
        Ok(AppUpdateInfo {
            available: true,
            current,
            version: update.version.clone(),
            notes: update.body.unwrap_or_default(),
        })
    } else {
        Ok(AppUpdateInfo {
            available: false,
            current: current.clone(),
            version: current,
            notes: String::new(),
        })
    }
}

#[derive(Clone, Serialize)]
struct AppUpdateProgress {
    phase: String,
    downloaded: u64,
    total: u64,
}

#[tauri::command]
async fn install_app_update(app: AppHandle) -> Result<bool, String> {
    let updater = app.updater().map_err(|e| e.to_string())?;
    let update = updater.check().await.map_err(|e| e.to_string())?;
    if let Some(update) = update {
        let downloaded = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let downloaded_cb = downloaded.clone();
        let app_cb = app.clone();
        let bytes = update
            .download(
                move |chunk_len, total| {
                    let current = downloaded_cb
                        .fetch_add(chunk_len as u64, std::sync::atomic::Ordering::Relaxed)
                        + chunk_len as u64;
                    let _ = app_cb.emit(
                        "app-update-progress",
                        AppUpdateProgress {
                            phase: "downloading".to_string(),
                            downloaded: current,
                            total: total.unwrap_or(0),
                        },
                    );
                },
                || {},
            )
            .await
            .map_err(|e| e.to_string())?;
        let _ = app.emit(
            "app-update-progress",
            AppUpdateProgress {
                phase: "installing".to_string(),
                downloaded: downloaded.load(std::sync::atomic::Ordering::Relaxed),
                total: 0,
            },
        );
        update.install(bytes).map_err(|e| e.to_string())?;
        Ok(true)
    } else {
        Ok(false)
    }
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn toggle_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let visible = w.is_visible().unwrap_or(false);
        let minimized = w.is_minimized().unwrap_or(false);
        let focused = w.is_focused().unwrap_or(false);
        if visible && !minimized && focused {
            let _ = w.hide();
        } else {
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
        }
    }
}

#[tauri::command]
fn show_main_window(app: AppHandle) {
    show_main(&app);
}

#[tauri::command]
fn main_ready(app: AppHandle) {
    if std::env::args().any(|a| a == "--minimized") {
        return;
    }
    show_main(&app);
}

#[tauri::command]
fn set_window_theme(window: tauri::Window, theme: String) -> Result<(), String> {
    let t = if theme == "dark" {
        tauri::Theme::Dark
    } else {
        tauri::Theme::Light
    };
    window.set_theme(Some(t)).map_err(|e| e.to_string())
}

#[tauri::command]
fn hide_float_window(app: AppHandle) {
    if let Some(w) = app.get_webview_window("float") {
        let _ = w.hide();
    }
}

fn toggle_float(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("float") {
        if w.is_visible().unwrap_or(false) {
            let _ = w.hide();
        } else {
            let _ = w.show();
            let _ = w.set_focus();
        }
    }
}

fn show_settings(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("settings") {
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn main() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main(app);
        }))
        .plugin(tauri_plugin_notification::init())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| {
                    if event.state != ShortcutState::Pressed {
                        return;
                    }
                    let cfg = read_shortcuts(app);
                    if cfg.main_enabled && shortcut_matches(shortcut, &cfg.main) {
                        toggle_main(app);
                    } else if cfg.float_enabled && shortcut_matches(shortcut, &cfg.float) {
                        toggle_float(app);
                    }
                })
                .build(),
        )
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(SidecarState::default())
        .invoke_handler(tauri::generate_handler![
            get_device_config,
            sidecar_status,
            sidecar_version,
            check_sidecar_update,
            check_app_update,
            install_app_update,
            get_shortcuts,
            save_shortcuts,
            autostart_enabled,
            set_autostart,
            create_desktop_shortcut,
            save_device_config,
            restart_sidecar,
            show_main_window,
            main_ready,
            set_window_theme,
            hide_float_window
        ])
        .setup(|app| {
            let _ = app.handle().plugin(tauri_plugin_autostart::init(
                tauri_plugin_autostart::MacosLauncher::LaunchAgent,
                Some(vec!["--minimized"]),
            ));

            let cfg = read_device_config(app.handle());
            let state = app.state::<SidecarState>();
            if !cfg.token.is_empty() {
                let _ = start_sidecar(app.handle(), state.inner(), &cfg);
            }
            let shortcut_cfg = read_shortcuts(app.handle());
            if let Err(e) = apply_shortcuts(app.handle(), &shortcut_cfg) {
                eprintln!("[hive] register shortcuts failed: {e}");
            }
            let update_handle = app.handle().clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_secs(3));
                let _ = check_sidecar_update_inner(&update_handle, true);
            });
            let fallback_handle = app.handle().clone();
            thread::spawn(move || {
                thread::sleep(Duration::from_secs(20));
                if !std::env::args().any(|a| a == "--minimized") {
                    if let Some(w) = fallback_handle.get_webview_window("main") {
                        if !w.is_visible().unwrap_or(false) {
                            let _ = w.show();
                        }
                    }
                }
            });

            let show_i = MenuItem::with_id(app, "show", "\u{663e}\u{793a}\u{4e3b}\u{7a97}\u{53e3}", true, None::<&str>)?;
            let float_i = MenuItem::with_id(app, "float", "\u{60ac}\u{6d6e}\u{7a97}", true, None::<&str>)?;
            let settings_i = MenuItem::with_id(app, "settings", "\u{8bbe}\u{5907}\u{8bbe}\u{7f6e}", true, None::<&str>)?;
            let notify_i = MenuItem::with_id(app, "notify", "\u{6d4b}\u{8bd5}\u{901a}\u{77e5}", true, None::<&str>)?;
            let auto_i = MenuItem::with_id(app, "autostart", "\u{5207}\u{6362}\u{5f00}\u{673a}\u{81ea}\u{542f}", true, None::<&str>)?;
            let update_i = MenuItem::with_id(app, "update", "\u{68c0}\u{67e5}\u{66f4}\u{65b0}", true, None::<&str>)?;
            let quit_i = MenuItem::with_id(app, "quit", "\u{9000}\u{51fa}", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let menu = Menu::new(app)?;
            menu.append(&show_i)?;
            menu.append(&float_i)?;
            menu.append(&settings_i)?;
            menu.append(&notify_i)?;
            menu.append(&auto_i)?;
            menu.append(&update_i)?;
            menu.append(&sep)?;
            menu.append(&quit_i)?;

            let tray = TrayIconBuilder::new()
                .icon(app.default_window_icon().unwrap().clone())
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "show" => show_main(app),
                    "float" => toggle_float(app),
                    "settings" => show_settings(app),
                    "notify" => {
                        let _ = app
                            .notification()
                            .builder()
                            .title("Hive")
                            .body("\u{8bbe}\u{5907}\u{8282}\u{70b9}\u{901a}\u{77e5}\u{6d4b}\u{8bd5}")
                            .show();
                    }
                    "autostart" => {
                        let manager = app.autolaunch();
                        let enabled = manager.is_enabled().unwrap_or(false);
                        if enabled {
                            let _ = manager.disable();
                        } else {
                            let _ = manager.enable();
                        }
                    }
                    "update" => {
                        let handle = app.clone();
                        thread::spawn(move || {
                            let msg = match check_sidecar_update_inner(&handle, false) {
                                Ok(r) => r.message,
                                Err(e) => format!("\u{68c0}\u{67e5}\u{66f4}\u{65b0}\u{5931}\u{8d25}: {e}"),
                            };
                            let _ = handle
                                .notification()
                                .builder()
                                .title("Hive")
                                .body(msg)
                                .show();
                        });
                    }
                    "quit" => {
                        stop_sidecar(app.state::<SidecarState>().inner());
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main(tray.app_handle());
                    }
                })
                .build(app)?;
            // Keep the TrayIcon handle alive for the app lifetime.
            std::mem::forget(tray);

            if std::env::args().any(|a| a == "--minimized") {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.hide();
                }
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(window.label(), "main" | "float" | "settings") {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("error while building Hive desktop");

    app.run(|app_handle, event| {
        if let tauri::RunEvent::Exit = event {
            stop_sidecar(app_handle.state::<SidecarState>().inner());
        }
    });
}
