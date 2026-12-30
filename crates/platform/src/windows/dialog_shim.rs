// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Windows enable/disable/status operations for the per-user (`HKCU`) Common Item Dialog COM shim
//! (`arke_dialog_shim.dll`) and modal owner window parenting for Arke Picker.
//!
//! Only writes under `HKCU\Software\Classes\CLSID\{...}` (via [`UserRegistry`]) and Arke's own
//! `%LOCALAPPDATA%\Arke\dialog-shim.json`. Never touches `HKLM` or system files.

use std::path::{Path, PathBuf};

use arke_core::dialog_shim::{
    DialogShimConfig, EXCLUDE_LIST_FILE, KILL_SWITCH_ENV, KILL_SWITCH_FILE, SHIM_CONFIG_FILE,
    SHIM_DLL_NAME, SHIM_LOG_FILE, ShimRegStatus, env_kill_switch_active, register, status,
    unregister,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{GWLP_HWNDPARENT, SetWindowLongPtrW};

use crate::types::WindowRef;
use crate::windows::registry::UserRegistry;

/// Full status snapshot reported by `arke.exe --dialog-status`.
#[derive(Clone, Debug)]
pub struct FullStatus {
    /// HKCU COM registration status for both Open and Save dialog CLSIDs.
    pub reg: ShimRegStatus,
    /// Expected path of `arke_dialog_shim.dll` next to `arke.exe`.
    pub expected_dll: Option<PathBuf>,
    /// Whether the shim DLL exists on disk at `expected_dll` (or the registered path).
    pub dll_exists: bool,
    /// Current `arke.exe` path.
    pub arke_exe: Option<PathBuf>,
    /// `%LOCALAPPDATA%\Arke\dialog-shim.json` path.
    pub config_path: Option<PathBuf>,
    /// Parsed config file, if present and valid.
    pub config: Option<DialogShimConfig>,
    /// Whether `ARKE_NATIVE_DIALOG` env kill switch is active in this environment.
    pub env_kill_switch: bool,
    /// Whether `%LOCALAPPDATA%\Arke\dialog-shim.disabled` kill-switch file exists.
    pub file_kill_switch: bool,
    /// Path to the kill-switch file.
    pub kill_switch_file: Option<PathBuf>,
    /// Path to the optional user process exclusion list.
    pub exclude_file: Option<PathBuf>,
    /// Path to the shim log file.
    pub log_file: Option<PathBuf>,
}

/// Directory where the COM shim reads its config, kill switch, exclusions, and writes its log:
/// `%LOCALAPPDATA%\Arke` (never portable-redirected, so host processes always know where to look).
pub fn shim_data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join(crate::paths::APP_DIR))
}

/// Resolves the shim DLL path: `override_dll` if supplied, else `arke_dialog_shim.dll` beside
/// `arke.exe`.
pub fn resolve_shim_dll(override_dll: Option<&Path>) -> Result<(PathBuf, PathBuf), String> {
    let exe = crate::paths::own_exe().map_err(|e| format!("cannot locate arke.exe: {e}"))?;
    let dll = match override_dll {
        Some(path) => path.to_path_buf(),
        None => exe
            .parent()
            .ok_or_else(|| "arke.exe has no parent directory".to_owned())?
            .join(SHIM_DLL_NAME),
    };
    Ok((exe, dll))
}

/// Enables the per-user HKCU Common Item Dialog shim.
///
/// Verifies `arke_dialog_shim.dll` exists on disk before touching the registry, writes
/// `%LOCALAPPDATA%\Arke\dialog-shim.json`, removes any stale `dialog-shim.disabled` kill-switch
/// file, and registers both `CLSID_FileOpenDialog` and `CLSID_FileSaveDialog` under
/// `HKCU\Software\Classes\CLSID`.
pub fn enable(override_dll: Option<&Path>) -> Result<FullStatus, String> {
    let (exe, dll) = resolve_shim_dll(override_dll)?;
    if !dll.is_file() {
        return Err(format!(
            "dialog shim DLL not found at {}. Build `arke-dialog-shim` and place {} next to arke.exe first.",
            dll.display(),
            SHIM_DLL_NAME
        ));
    }
    let data_dir = shim_data_dir()
        .ok_or_else(|| "LOCALAPPDATA is not set; cannot write dialog-shim.json".to_owned())?;
    std::fs::create_dir_all(&data_dir)
        .map_err(|e| format!("cannot create {}: {e}", data_dir.display()))?;

    let config = DialogShimConfig {
        enabled: true,
        arke_exe: exe,
        shim_dll: dll.clone(),
    };
    let config_path = data_dir.join(SHIM_CONFIG_FILE);
    let json = serde_json::to_string_pretty(&config)
        .map_err(|e| format!("cannot serialize dialog-shim.json: {e}"))?;
    std::fs::write(&config_path, json)
        .map_err(|e| format!("cannot write {}: {e}", config_path.display()))?;

    let kill_file = data_dir.join(KILL_SWITCH_FILE);
    if kill_file.exists() {
        let _ = std::fs::remove_file(&kill_file);
    }

    register(&UserRegistry, &dll).map_err(|e| format!("HKCU COM registration failed: {e}"))?;
    current_status()
}

/// Disables the per-user HKCU Common Item Dialog shim cleanly (one-command recovery).
///
/// Unregisters both HKCU CLSIDs and marks `dialog-shim.json` disabled. Safe to call even if the
/// DLL was moved/deleted or the shim was never enabled.
pub fn disable() -> Result<bool, String> {
    let removed =
        unregister(&UserRegistry).map_err(|e| format!("HKCU COM unregister failed: {e}"))?;
    if let Some(data_dir) = shim_data_dir() {
        let config_path = data_dir.join(SHIM_CONFIG_FILE);
        if let Ok(text) = std::fs::read_to_string(&config_path)
            && let Ok(mut cfg) = serde_json::from_str::<DialogShimConfig>(&text)
        {
            cfg.enabled = false;
            if let Ok(updated) = serde_json::to_string_pretty(&cfg) {
                let _ = std::fs::write(&config_path, updated);
            }
        }
    }
    Ok(removed)
}

/// Reads the full status of the HKCU Common Item Dialog shim.
pub fn current_status() -> Result<FullStatus, String> {
    let reg = status(&UserRegistry).map_err(|e| format!("HKCU status read failed: {e}"))?;
    let arke_exe = crate::paths::own_exe().ok();
    let expected_dll = arke_exe
        .as_deref()
        .and_then(Path::parent)
        .map(|p| p.join(SHIM_DLL_NAME));
    let dll_to_check = reg.open.dll_path.as_deref().or(expected_dll.as_deref());
    let dll_exists = dll_to_check.is_some_and(Path::is_file);
    let data_dir = shim_data_dir();
    let config_path = data_dir.as_ref().map(|d| d.join(SHIM_CONFIG_FILE));
    let config = config_path
        .as_deref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<DialogShimConfig>(&s).ok());
    let kill_switch_file = data_dir.as_ref().map(|d| d.join(KILL_SWITCH_FILE));
    let file_kill_switch = kill_switch_file.as_deref().is_some_and(Path::exists);
    let env_kill_switch = env_kill_switch_active(std::env::var(KILL_SWITCH_ENV).ok().as_deref());
    let exclude_file = data_dir.as_ref().map(|d| d.join(EXCLUDE_LIST_FILE));
    let log_file = data_dir.as_ref().map(|d| d.join(SHIM_LOG_FILE));
    Ok(FullStatus {
        reg,
        expected_dll,
        dll_exists,
        arke_exe,
        config_path,
        config,
        env_kill_switch,
        file_kill_switch,
        kill_switch_file,
        exclude_file,
        log_file,
    })
}

/// Parents the Arke Picker modal window to the calling host window so it stays on top of it
/// without blocking its own message loop.
pub fn set_window_owner(child: WindowRef, owner: WindowRef) {
    let child_hwnd = HWND(child.raw() as *mut core::ffi::c_void);
    // SAFETY: Setting GWLP_HWNDPARENT on our own top-level picker HWND to a valid owner HWND
    // keeps the picker z-ordered above the host app.
    let _ = unsafe { SetWindowLongPtrW(child_hwnd, GWLP_HWNDPARENT, owner.raw()) };
}
