#![cfg_attr(windows, windows_subsystem = "windows")]

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, PhysicalPosition, State,
    WebviewUrl, WebviewWindowBuilder, WindowEvent,
};
use tauri_plugin_autostart::ManagerExt as AutostartExt;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_updater::UpdaterExt;

#[derive(Default)]
struct SidecarState {
    child: Mutex<Option<Child>>,
}

const FLOAT_W: f64 = 56.0;
const FLOAT_H: f64 = 156.0;
const FLOAT_OFFSET: f64 = 10.0;
const FLOAT_GAP: f64 = 10.0;
const FLOAT_MARGIN: f64 = 10.0;
const STRIP_W: f64 = 14.0;
const STRIP_H: f64 = 120.0;

#[derive(Clone, Serialize, Deserialize)]
struct FloatConfig {
    #[serde(default = "default_float_scale")]
    scale: f64,
    #[serde(default = "default_true")]
    sound: bool,
    #[serde(default = "default_float_edge")]
    edge: String,
    #[serde(default)]
    x: Option<f64>,
    #[serde(default)]
    y: Option<f64>,
}

fn default_float_scale() -> f64 { 1.0 }
fn default_float_edge() -> String { "right".to_string() }

impl Default for FloatConfig {
    fn default() -> Self {
        Self { scale: 1.0, sound: true, edge: "right".to_string(), x: None, y: None }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct FloatSessionInput {
    id: String,
    #[serde(default)]
    title: String,
}

struct FloatRuntime {
    config: Mutex<FloatConfig>,
    mode: Mutex<String>,
    visible: AtomicBool,
    docked: AtomicBool,
    restored_from_strip: AtomicBool,
    syncing: AtomicBool,
    hover_count: AtomicUsize,
    hover_seq: AtomicU64,
    strip_seq: AtomicU64,
    drag_seq: AtomicU64,
    notif_seq: AtomicU64,
    notif_map: Mutex<HashMap<i32, String>>,
    sessions: Mutex<Vec<FloatSessionInput>>,
    positions: Mutex<HashMap<String, (i32, i32)>>,
    skip_blur: AtomicBool,
}

impl Default for FloatRuntime {
    fn default() -> Self {
        Self {
            config: Mutex::new(FloatConfig::default()),
            mode: Mutex::new("stacked".to_string()),
            visible: AtomicBool::new(false),
            docked: AtomicBool::new(false),
            restored_from_strip: AtomicBool::new(false),
            syncing: AtomicBool::new(false),
            hover_count: AtomicUsize::new(0),
            hover_seq: AtomicU64::new(0),
            strip_seq: AtomicU64::new(0),
            drag_seq: AtomicU64::new(0),
            notif_seq: AtomicU64::new(1),
            notif_map: Mutex::new(HashMap::new()),
            sessions: Mutex::new(Vec::new()),
            positions: Mutex::new(HashMap::new()),
            skip_blur: AtomicBool::new(false),
        }
    }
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

fn float_config_path(app: &AppHandle) -> PathBuf {
    app.path()
        .app_config_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("float.json")
}

fn read_float_config(app: &AppHandle) -> FloatConfig {
    fs::read_to_string(float_config_path(app))
        .ok()
        .and_then(|raw| serde_json::from_str::<FloatConfig>(&raw).ok())
        .unwrap_or_default()
}

fn save_float_config(app: &AppHandle, cfg: &FloatConfig) {
    if let Some(dir) = float_config_path(app).parent() {
        let _ = fs::create_dir_all(dir);
    }
    if let Ok(raw) = serde_json::to_string_pretty(cfg) {
        let _ = fs::write(float_config_path(app), raw);
    }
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
        // 不走插件自带的 install：它在 tokio 线程里直接 process::exit(0)，
        // 会让 WebView2 的 DLL 卸载卡死，表现为托盘残留、界面卡住、无法退出。
        // 这里把安装包落盘，交给一个独立的 cmd 延时静默安装并重启，然后主线程干净退出。
        let is_pe = bytes.len() > 2 && &bytes[0..2] == b"MZ";
        if !is_pe {
            update.install(bytes).map_err(|e| e.to_string())?;
            return Ok(true);
        }
        let dir = std::env::temp_dir().join("hive-update");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let setup = dir.join(format!("Hive_{}_x64-setup.exe", update.version));
        fs::write(&setup, &bytes).map_err(|e| e.to_string())?;
        let script = format!(
            "/C ping -n 4 127.0.0.1 >nul & start \"\" \"{}\" /S /R /UPDATE",
            setup.display()
        );
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            Command::new("cmd")
                .args(["/C", &script])
                .creation_flags(0x08000000)
                .spawn()
                .map_err(|e| e.to_string())?;
        }
        #[cfg(not(windows))]
        {
            let _ = &script;
            update.install(bytes).map_err(|e| e.to_string())?;
            return Ok(true);
        }
        let app2 = app.clone();
        let _ = app.run_on_main_thread(move || {
            app2.exit(0);
        });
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
    set_float_visible_inner(&app, false);
}

fn toggle_float(app: &AppHandle) {
    let rt = app.state::<FloatRuntime>();
    let next = !rt.visible.load(Ordering::Relaxed);
    set_float_visible_inner(app, next);
}

fn safe_label_part(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

fn float_session_label(sid: &str) -> String {
    format!("float_s_{}", safe_label_part(sid))
}

fn session_window_label(sid: &str) -> String {
    format!("session_{}", safe_label_part(sid))
}

fn is_float_capsule_label(label: &str) -> bool {
    label == "float" || label.starts_with("float_s_")
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn monitor_size(app: &AppHandle) -> (f64, f64, f64) {
    if let Ok(Some(m)) = app.primary_monitor() {
        let sf = m.scale_factor();
        return (m.size().width as f64 / sf, m.size().height as f64 / sf, sf);
    }
    (1920.0, 1080.0, 1.0)
}

fn float_scale(app: &AppHandle) -> f64 {
    let rt = app.state::<FloatRuntime>();
    let v = rt.config.lock().unwrap().scale.clamp(0.7, 1.5);
    v
}

fn float_capsule_labels(app: &AppHandle) -> Vec<String> {
    let rt = app.state::<FloatRuntime>();
    let mut labels = vec!["float".to_string()];
    for s in rt.sessions.lock().unwrap().iter() {
        labels.push(float_session_label(&s.id));
    }
    labels
}

fn place_window(app: &AppHandle, label: &str, x: f64, y: f64, w: f64, h: f64) {
    if let Some(win) = app.get_webview_window(label) {
        let _ = win.set_size(LogicalSize::new(w, h));
        let _ = win.set_position(LogicalPosition::new(x, y));
    }
}

fn show_window(app: &AppHandle, label: &str, show: bool) {
    if let Some(win) = app.get_webview_window(label) {
        if show {
            let _ = win.show();
        } else {
            let _ = win.hide();
        }
    }
}

fn record_positions(app: &AppHandle, labels: &[String]) {
    let rt = app.state::<FloatRuntime>();
    let mut map = rt.positions.lock().unwrap();
    for label in labels {
        if let Some(win) = app.get_webview_window(label) {
            if let Ok(pos) = win.outer_position() {
                map.insert(label.clone(), (pos.x, pos.y));
            }
        }
    }
}

fn create_float_session_window(app: &AppHandle, sid: &str, scale: f64) -> Result<(), String> {
    let label = float_session_label(sid);
    if app.get_webview_window(&label).is_some() {
        return Ok(());
    }
    let url = format!(
        "http://60.204.204.95/?mode=float&view=session&session={}",
        url_encode(sid)
    );
    let parsed = tauri::Url::parse(&url).map_err(|e| e.to_string())?;
    WebviewWindowBuilder::new(app, label.as_str(), WebviewUrl::External(parsed))
        .title("Hive 会话")
        .inner_size(FLOAT_W * scale, FLOAT_H * scale)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        .build()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn ensure_strip_window(app: &AppHandle, scale: f64) -> Result<(), String> {
    if app.get_webview_window("float_strip").is_some() {
        return Ok(());
    }
    let url = "http://60.204.204.95/?mode=float&view=strip";
    let parsed = tauri::Url::parse(url).map_err(|e| e.to_string())?;
    WebviewWindowBuilder::new(app, "float_strip", WebviewUrl::External(parsed))
        .title("Hive")
        .inner_size(STRIP_W * scale, STRIP_H * scale)
        .resizable(false)
        .decorations(false)
        .transparent(true)
        .shadow(false)
        .always_on_top(true)
        .skip_taskbar(true)
        .visible(false)
        .build()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn layout_float(app: &AppHandle) {
    let rt = app.state::<FloatRuntime>();
    let visible = rt.visible.load(Ordering::Relaxed);
    let mode = rt.mode.lock().unwrap().clone();
    let cfg = rt.config.lock().unwrap().clone();
    let sessions = rt.sessions.lock().unwrap().clone();
    let labels = float_capsule_labels(app);
    let scale = cfg.scale.clamp(0.7, 1.5);
    let w = FLOAT_W * scale;
    let h = FLOAT_H * scale;
    let (screen_w, screen_h, _sf) = monitor_size(app);

    if !visible {
        for label in &labels {
            show_window(app, label, false);
        }
        show_window(app, "float_strip", false);
        return;
    }

    if mode == "strip" {
        for label in &labels {
            show_window(app, label, false);
        }
        let sw = STRIP_W * scale;
        let sh = STRIP_H * scale;
        let edge = if cfg.edge == "left" { "left" } else { "right" };
        let x = if edge == "left" { 0.0 } else { screen_w - sw };
        let y = cfg.y.unwrap_or((screen_h - sh) / 2.0).clamp(0.0, (screen_h - sh).max(0.0));
        place_window(app, "float_strip", x, y, sw, sh);
        show_window(app, "float_strip", true);
        return;
    }

    show_window(app, "float_strip", false);
    let mut placements: Vec<(String, f64, f64)> = Vec::new();
    if mode == "expanded" {
        let all: Vec<String> = labels.clone();
        let cols = (((screen_w - 2.0 * FLOAT_MARGIN + FLOAT_GAP) / (w + FLOAT_GAP))
            .floor()
            .max(1.0)) as usize;
        let rows = ((all.len() + cols - 1) / cols).max(1);
        let total_w = cols as f64 * w + (cols as f64 - 1.0) * FLOAT_GAP;
        let total_h = rows as f64 * h + (rows as f64 - 1.0) * FLOAT_GAP;
        let start_x = (screen_w - total_w) / 2.0;
        let start_y = (screen_h - total_h) / 2.0;
        for (i, label) in all.iter().enumerate() {
            let r = i / cols;
            let c = i % cols;
            placements.push((label.clone(), start_x + c as f64 * (w + FLOAT_GAP), start_y + r as f64 * (h + FLOAT_GAP)));
        }
    } else {
        let n = sessions.len() as f64;
        let stack_w = w + n * FLOAT_OFFSET * scale;
        let docked = rt.docked.load(Ordering::Relaxed) || rt.restored_from_strip.load(Ordering::Relaxed);
        let mut x = if docked {
            if cfg.edge == "left" { FLOAT_MARGIN } else { screen_w - stack_w - FLOAT_MARGIN }
        } else {
            cfg.x.unwrap_or((screen_w - stack_w) / 2.0)
        };
        let mut y = cfg.y.unwrap_or((screen_h - h) / 2.0);
        x = x.clamp(0.0, (screen_w - stack_w).max(0.0));
        y = y.clamp(0.0, (screen_h - h).max(0.0));
        placements.push(("float".to_string(), x, y));
        for (i, s) in sessions.iter().enumerate() {
            placements.push((
                float_session_label(&s.id),
                x + (i as f64 + 1.0) * FLOAT_OFFSET * scale,
                y,
            ));
        }
    }

    rt.syncing.store(true, Ordering::Relaxed);
    for (label, x, y) in &placements {
        place_window(app, label, *x, *y, w, h);
    }
    for (label, _, _) in &placements {
        show_window(app, label, true);
    }
    if let Some(win) = app.get_webview_window("float") {
        let _ = win.show();
    }
    record_positions(app, &labels);
    let app2 = app.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(120));
        app2.state::<FloatRuntime>().syncing.store(false, Ordering::Relaxed);
    });
}

fn set_float_mode(app: &AppHandle, mode: &str) {
    let rt = app.state::<FloatRuntime>();
    *rt.mode.lock().unwrap() = mode.to_string();
    rt.strip_seq.fetch_add(1, Ordering::Relaxed);
    if mode == "strip" {
        rt.docked.store(true, Ordering::Relaxed);
        rt.restored_from_strip.store(false, Ordering::Relaxed);
    }
    if mode == "expanded" {
        rt.restored_from_strip.store(false, Ordering::Relaxed);
    }
    layout_float(app);
}

fn schedule_strip(app: &AppHandle, ms: u64) {
    let rt = app.state::<FloatRuntime>();
    let seq = rt.strip_seq.fetch_add(1, Ordering::Relaxed) + 1;
    let app2 = app.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(ms));
        let rt = app2.state::<FloatRuntime>();
        if rt.strip_seq.load(Ordering::Relaxed) != seq { return; }
        if !rt.visible.load(Ordering::Relaxed) { return; }
        if *rt.mode.lock().unwrap() != "stacked" { return; }
        set_float_mode(&app2, "strip");
    });
}

fn set_float_visible_inner(app: &AppHandle, visible: bool) {
    let rt = app.state::<FloatRuntime>();
    rt.visible.store(visible, Ordering::Relaxed);
    rt.strip_seq.fetch_add(1, Ordering::Relaxed);
    layout_float(app);
}

#[tauri::command]
fn set_float_visible(app: AppHandle, visible: bool) {
    set_float_visible_inner(&app, visible);
}

#[tauri::command]
fn get_float_config(app: AppHandle) -> FloatConfig {
    app.state::<FloatRuntime>().config.lock().unwrap().clone()
}

#[tauri::command]
fn set_float_config(app: AppHandle, scale: f64, sound: bool) {
    let rt = app.state::<FloatRuntime>();
    let mut cfg = rt.config.lock().unwrap();
    cfg.scale = scale.clamp(0.7, 1.5);
    cfg.sound = sound;
    let snapshot = cfg.clone();
    drop(cfg);
    save_float_config(&app, &snapshot);
    layout_float(&app);
}

#[tauri::command]
fn reset_float_position(app: AppHandle) {
    let rt = app.state::<FloatRuntime>();
    {
        let mut cfg = rt.config.lock().unwrap();
        cfg.x = None;
        cfg.y = None;
        save_float_config(&app, &cfg);
    }
    rt.docked.store(false, Ordering::Relaxed);
    rt.restored_from_strip.store(false, Ordering::Relaxed);
    *rt.mode.lock().unwrap() = "stacked".to_string();
    layout_float(&app);
}

#[tauri::command]
async fn sync_float_windows(app: AppHandle, sessions: Vec<FloatSessionInput>) {
    let rt = app.state::<FloatRuntime>();
    let scale = float_scale(&app);
    let old_ids: Vec<String> = rt.sessions.lock().unwrap().iter().map(|s| s.id.clone()).collect();
    let new_ids: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();
    let changed = old_ids != new_ids;
    if changed {
        for s in &sessions {
            if let Err(e) = create_float_session_window(&app, &s.id, scale) {
                eprintln!("[hive] create float session window failed: {e}");
            }
        }
        let desired: HashSet<String> = sessions.iter().map(|s| float_session_label(&s.id)).collect();
        let existing: Vec<String> = app.webview_windows().keys()
            .filter(|l| l.starts_with("float_s_"))
            .cloned()
            .collect();
        for label in existing {
            if !desired.contains(&label) {
                if let Some(win) = app.get_webview_window(&label) {
                    let _ = win.close();
                }
            }
        }
        *rt.sessions.lock().unwrap() = sessions;
    }
    if changed && rt.visible.load(Ordering::Relaxed) {
        layout_float(&app);
    }
}

#[tauri::command]
async fn float_click(app: AppHandle, kind: String, session_id: String) {
    let rt = app.state::<FloatRuntime>();
    let mode = rt.mode.lock().unwrap().clone();
    if mode == "strip" {
        float_restore_stack(app);
        return;
    }
    if mode == "stacked" {
        set_float_mode(&app, "expanded");
        return;
    }
    rt.skip_blur.store(true, Ordering::Relaxed);
    let app2 = app.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(600));
        app2.state::<FloatRuntime>().skip_blur.store(false, Ordering::Relaxed);
    });
    if kind == "overview" {
        show_main(&app);
    } else {
        open_session_window(&app, &session_id);
    }
}

#[tauri::command]
fn float_hover_enter(app: AppHandle) {
    let rt = app.state::<FloatRuntime>();
    rt.hover_count.fetch_add(1, Ordering::Relaxed);
    rt.hover_seq.fetch_add(1, Ordering::Relaxed);
    rt.strip_seq.fetch_add(1, Ordering::Relaxed);
}

#[tauri::command]
fn float_hover_leave(app: AppHandle) {
    let rt = app.state::<FloatRuntime>();
    let cur = rt.hover_count.load(Ordering::Relaxed);
    if cur > 0 {
        let _ = rt.hover_count.fetch_sub(1, Ordering::Relaxed);
    }
    let seq = rt.hover_seq.fetch_add(1, Ordering::Relaxed) + 1;
    let app2 = app.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(260));
        let rt = app2.state::<FloatRuntime>();
        if rt.hover_seq.load(Ordering::Relaxed) != seq { return; }
        if rt.hover_count.load(Ordering::Relaxed) > 0 { return; }
        if *rt.mode.lock().unwrap() != "stacked" { return; }
        if !rt.restored_from_strip.load(Ordering::Relaxed) { return; }
        set_float_mode(&app2, "strip");
    });
}

#[tauri::command]
fn float_restore_stack(app: AppHandle) {
    let rt = app.state::<FloatRuntime>();
    if *rt.mode.lock().unwrap() == "strip" {
        rt.restored_from_strip.store(true, Ordering::Relaxed);
        rt.docked.store(true, Ordering::Relaxed);
        set_float_mode(&app, "stacked");
        rt.restored_from_strip.store(true, Ordering::Relaxed);
    }
}

#[tauri::command]
fn float_status_changed(app: AppHandle, session_id: String, title: String, color: String) {
    let rt = app.state::<FloatRuntime>();
    let mode = rt.mode.lock().unwrap().clone();
    if mode != "expanded" {
        if mode == "strip" {
            rt.docked.store(true, Ordering::Relaxed);
            set_float_mode(&app, "stacked");
        }
        schedule_strip(&app, 3000);
    }
    let _ = app.emit("float-pop", ());
    let cfg = rt.config.lock().unwrap().clone();
    let nid = rt.notif_seq.fetch_add(1, Ordering::Relaxed) as i32;
    rt.notif_map.lock().unwrap().insert(nid, session_id.clone());
    let label = match color.as_str() {
        "red" => "待确认",
        "yellow" => "执行中",
        "green" => "已完成，未读",
        _ => "状态更新",
    };
    let body = format!("{} · {}", title, label);
    let mut builder = app.notification().builder().id(nid).title("Hive").body(body);
    if cfg.sound {
        builder = builder.sound("Default");
    }
    let _ = builder.show();
}

#[tauri::command]
async fn float_open_session(app: AppHandle, session_id: String) {
    open_session_window(&app, &session_id);
}

fn open_session_window(app: &AppHandle, sid: &str) {
    let label = session_window_label(sid);
    if let Some(win) = app.get_webview_window(&label) {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        return;
    }
    let url = format!(
        "http://60.204.204.95/?mode=session&session={}",
        url_encode(sid)
    );
    match tauri::Url::parse(&url) {
        Ok(parsed) => {
            let _ = WebviewWindowBuilder::new(app, label.as_str(), WebviewUrl::External(parsed))
                .title("Hive 会话")
                .inner_size(1000.0, 700.0)
                .min_inner_size(760.0, 520.0)
                .resizable(true)
                .center()
                .build();
        }
        Err(e) => eprintln!("[hive] open session url failed: {e}"),
    }
}

fn any_float_focused(app: &AppHandle) -> bool {
    for label in float_capsule_labels(app) {
        if let Some(win) = app.get_webview_window(&label) {
            if win.is_focused().unwrap_or(false) {
                return true;
            }
        }
    }
    false
}

fn handle_float_blur(app: &AppHandle) {
    let rt = app.state::<FloatRuntime>();
    if rt.skip_blur.load(Ordering::Relaxed) { return; }
    if *rt.mode.lock().unwrap() != "expanded" { return; }
    let app2 = app.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(140));
        let rt = app2.state::<FloatRuntime>();
        if *rt.mode.lock().unwrap() != "expanded" { return; }
        if any_float_focused(&app2) { return; }
        set_float_mode(&app2, "stacked");
        schedule_strip(&app2, 3000);
    });
}

fn handle_float_moved(app: &AppHandle, label: &str, pos: PhysicalPosition<i32>) {
    if !is_float_capsule_label(label) { return; }
    let rt = app.state::<FloatRuntime>();
    if rt.syncing.load(Ordering::Relaxed) { return; }
    let old = {
        let mut map = rt.positions.lock().unwrap();
        let old = map.get(label).copied();
        map.insert(label.to_string(), (pos.x, pos.y));
        old
    };
    if let Some((ox, oy)) = old {
        let dx = pos.x - ox;
        let dy = pos.y - oy;
        if dx != 0 || dy != 0 {
            let others: Vec<(String, i32, i32)> = {
                let map = rt.positions.lock().unwrap();
                map.iter()
                    .filter(|(k, _)| k.as_str() != label)
                    .map(|(k, (x, y))| (k.clone(), *x, *y))
                    .collect()
            };
            for (other, x, y) in others {
                let nx = x + dx;
                let ny = y + dy;
                rt.positions.lock().unwrap().insert(other.clone(), (nx, ny));
                if let Some(win) = app.get_webview_window(&other) {
                    let _ = win.set_position(PhysicalPosition::new(nx, ny));
                }
            }
        }
    }
    schedule_dock_check(app);
}

fn schedule_dock_check(app: &AppHandle) {
    let rt = app.state::<FloatRuntime>();
    let seq = rt.drag_seq.fetch_add(1, Ordering::Relaxed) + 1;
    let app2 = app.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(360));
        let rt = app2.state::<FloatRuntime>();
        if rt.drag_seq.load(Ordering::Relaxed) != seq { return; }
        if !rt.visible.load(Ordering::Relaxed) { return; }
        if *rt.mode.lock().unwrap() == "strip" { return; }
        let (screen_w, screen_h, sf) = monitor_size(&app2);
        let mut min_x = f64::MAX;
        let mut max_x = f64::MIN;
        for label in float_capsule_labels(&app2) {
            if let Some(win) = app2.get_webview_window(&label) {
                if let (Ok(pos), Ok(size)) = (win.outer_position(), win.outer_size()) {
                    min_x = min_x.min(pos.x as f64 / sf);
                    max_x = max_x.max((pos.x as f64 + size.width as f64) / sf);
                }
            }
        }
        if min_x == f64::MAX { return; }
        let threshold = 28.0;
        let edge = if min_x <= FLOAT_MARGIN + threshold {
            Some("left")
        } else if max_x >= screen_w - FLOAT_MARGIN - threshold {
            Some("right")
        } else {
            None
        };
        if let Some(edge) = edge {
            {
                let mut cfg = rt.config.lock().unwrap();
                cfg.edge = edge.to_string();
                save_float_config(&app2, &cfg);
            }
            set_float_mode(&app2, "strip");
        } else {
            if let Some(win) = app2.get_webview_window("float") {
                if let Ok(pos) = win.outer_position() {
                    let mut cfg = rt.config.lock().unwrap();
                    cfg.x = Some(pos.x as f64 / sf);
                    cfg.y = Some(pos.y as f64 / sf);
                    cfg.y = cfg.y.map(|y| y.clamp(0.0, (screen_h - FLOAT_H * cfg.scale).max(0.0)));
                    save_float_config(&app2, &cfg);
                }
            }
        }
    });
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
        .manage(FloatRuntime::default())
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
            hide_float_window,
            get_float_config,
            set_float_config,
            reset_float_position,
            set_float_visible,
            sync_float_windows,
            float_click,
            float_hover_enter,
            float_hover_leave,
            float_restore_stack,
            float_status_changed,
            float_open_session
        ])
        .setup(|app| {
            {
                let rt = app.state::<FloatRuntime>();
                *rt.config.lock().unwrap() = read_float_config(app.handle());
            }
            // 细长条窗口在这里预创建：layout_float 可能在同步命令里被调用，
            // 而 Windows 下在同步命令/事件回调里创建 webview 会死锁。
            {
                let scale = float_scale(app.handle());
                let _ = ensure_strip_window(app.handle(), scale);
            }
            let action_app = app.handle().clone();
            let _ = app.handle().notification().on_action(move |action| {
                if action.action_id() != "tap" { return; }
                let sid = action.notification()
                    .and_then(|n| action_app.state::<FloatRuntime>().notif_map.lock().unwrap().get(&n.id()).cloned());
                if let Some(sid) = sid {
                    let h = action_app.clone();
                    std::thread::spawn(move || open_session_window(&h, &sid));
                }
            });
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
            let label = window.label();
            if let WindowEvent::CloseRequested { api, .. } = event {
                if label == "main" || label == "float" || label == "settings"
                    || label == "float_strip" || label.starts_with("float_s_")
                {
                    api.prevent_close();
                    let _ = window.hide();
                }
                return;
            }
            if label == "float" || label.starts_with("float_s_") {
                match event {
                    WindowEvent::Moved(pos) => {
                        handle_float_moved(window.app_handle(), label, pos.clone());
                    }
                    WindowEvent::Focused(false) => {
                        handle_float_blur(window.app_handle());
                    }
                    _ => {}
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
