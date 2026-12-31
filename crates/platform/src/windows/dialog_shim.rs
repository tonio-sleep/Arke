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

/// Parents `child_hwnd` to `owner_ref`, optionally centers it on `owner_ref`'s monitor work area,
/// and returns whether the owner window itself has `WS_EX_TOPMOST`.
fn attach_and_center_on_owner(
    child_hwnd: HWND,
    owner_ref: WindowRef,
    center_on_owner: bool,
) -> (bool, bool) {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsWindow,
        SWP_NOACTIVATE, SWP_NOSIZE, SetWindowPos, WS_EX_TOPMOST,
    };

    if owner_ref.raw() == 0 {
        return (false, false);
    }
    let owner_hwnd = HWND(owner_ref.raw() as *mut core::ffi::c_void);
    // SAFETY: `IsWindow` validates the caller-provided owner HWND before use.
    if owner_hwnd == child_hwnd || !unsafe { IsWindow(Some(owner_hwnd)) }.as_bool() {
        return (false, false);
    }

    // Only set GWLP_HWNDPARENT when owner belongs to the SAME UI thread.
    // Cross-process/cross-thread GWLP_HWNDPARENT implicitly attaches two threads' Win32 input
    // queues; when the host app disables its owner window during a modal Show(), cross-thread
    // ownership corrupts keyboard focus and drops WM_KEYDOWN/WM_CHAR/Ctrl shortcuts.
    // SAFETY: `owner_hwnd` was validated by `IsWindow`.
    let owner_tid = unsafe { GetWindowThreadProcessId(owner_hwnd, None) };
    // SAFETY: Plain Win32 thread ID query.
    let cur_tid = unsafe { GetCurrentThreadId() };
    let cross_thread = owner_tid != 0 && owner_tid != cur_tid;
    if !cross_thread {
        // SAFETY: Same-thread ownership on our own top-level picker HWND.
        let _ = unsafe { SetWindowLongPtrW(child_hwnd, GWLP_HWNDPARENT, owner_ref.raw()) };
    }

    // SAFETY: `owner_hwnd` was validated by `IsWindow`.
    let ex_style = unsafe { GetWindowLongPtrW(owner_hwnd, GWL_EXSTYLE) } as u32;
    let owner_topmost = (ex_style & WS_EX_TOPMOST.0) != 0;

    if center_on_owner {
        let mut owner_rect = RECT::default();
        let mut child_rect = RECT::default();
        // SAFETY: Both HWNDs are valid and both out pointers are valid stack `RECT`s.
        let got_owner = unsafe { GetWindowRect(owner_hwnd, &raw mut owner_rect) }.is_ok();
        // SAFETY: Validated `child_hwnd` and stack `RECT`.
        let got_child = unsafe { GetWindowRect(child_hwnd, &raw mut child_rect) }.is_ok();
        if got_owner && got_child {
            let cw = (child_rect.right - child_rect.left).max(1);
            let ch = (child_rect.bottom - child_rect.top).max(1);
            let mut x = owner_rect.left + ((owner_rect.right - owner_rect.left) - cw) / 2;
            let mut y = owner_rect.top + ((owner_rect.bottom - owner_rect.top) - ch) / 2;

            // Clamp cleanly inside the owner's monitor work area.
            // SAFETY: Validated `owner_hwnd`.
            let monitor = unsafe { MonitorFromWindow(owner_hwnd, MONITOR_DEFAULTTONEAREST) };
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            // SAFETY: `info.cbSize` is initialized and pointer is valid.
            if unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
                let work = info.rcWork;
                x = x.clamp(work.left, (work.right - cw).max(work.left));
                y = y.clamp(work.top, (work.bottom - ch).max(work.top));
            }
            // SAFETY: Repositioning our own picker HWND without resizing.
            let _ =
                unsafe { SetWindowPos(child_hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE) };
        }
    }
    (owner_topmost, cross_thread)
}

/// Centers the Arke Picker modal window over `owner` (when provided), raises it decisively above
/// the requesting app, and gives it genuine Win32 foreground + keyboard focus (`SetActiveWindow`
/// + `SetFocus`) without cross-thread `GWLP_HWNDPARENT` input-queue corruption.
pub fn present_picker_window(child: WindowRef, owner: Option<WindowRef>, center_on_owner: bool) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::Input::KeyboardAndMouse::{SetActiveWindow, SetFocus};
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, HWND_NOTOPMOST,
        HWND_TOPMOST, IsWindow, SW_SHOWNORMAL, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW,
        SetForegroundWindow, SetWindowPos, ShowWindow,
    };

    let child_hwnd = HWND(child.raw() as *mut core::ffi::c_void);
    // SAFETY: `IsWindow` safely validates any HWND.
    if child_hwnd.0.is_null() || !unsafe { IsWindow(Some(child_hwnd)) }.as_bool() {
        return;
    }

    let (owner_topmost, cross_thread) = owner.map_or((false, false), |owner_ref| {
        attach_and_center_on_owner(child_hwnd, owner_ref, center_on_owner)
    });

    // Ensure visible and raise cleanly above the caller. For cross-process modal dialogs we keep
    // HWND_TOPMOST so the picker can never slip behind its disabled host app while still owning a
    // clean, independent Win32 keyboard input queue.
    // SAFETY: Validated `child_hwnd`.
    let _ = unsafe { ShowWindow(child_hwnd, SW_SHOWNORMAL) };
    // SAFETY: Validated `child_hwnd`.
    let _ = unsafe {
        SetWindowPos(
            child_hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        )
    };
    if !owner_topmost && !cross_thread {
        // SAFETY: Validated `child_hwnd`.
        let _ = unsafe {
            SetWindowPos(
                child_hwnd,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            )
        };
    }
    // SAFETY: Validated `child_hwnd`.
    let _ = unsafe { BringWindowToTop(child_hwnd) };
    // SAFETY: Validated `child_hwnd`.
    let got_fg = unsafe { SetForegroundWindow(child_hwnd) }.as_bool();
    if got_fg {
        // SAFETY: Validated `child_hwnd` now owns foreground; explicitly establish keyboard focus.
        let _ = unsafe { SetActiveWindow(child_hwnd) };
        // SAFETY: Validated `child_hwnd`.
        let _ = unsafe { SetFocus(Some(child_hwnd)) };
    } else {
        // SAFETY: Plain Win32 foreground query.
        let fg = unsafe { GetForegroundWindow() };
        if !fg.0.is_null() && fg != child_hwnd {
            // SAFETY: Validated `fg` HWND.
            let fg_tid = unsafe { GetWindowThreadProcessId(fg, None) };
            // SAFETY: Plain Win32 thread ID query.
            let cur_tid = unsafe { GetCurrentThreadId() };
            if fg_tid != 0 && fg_tid != cur_tid {
                // SAFETY: Paired attach/detach strictly around foreground + keyboard focus handoff.
                let attached = unsafe { AttachThreadInput(fg_tid, cur_tid, true) }.as_bool();
                // SAFETY: Validated `child_hwnd`.
                let _ = unsafe { BringWindowToTop(child_hwnd) };
                // SAFETY: Validated `child_hwnd`.
                let _ = unsafe { SetForegroundWindow(child_hwnd) };
                // SAFETY: Validated `child_hwnd`.
                let _ = unsafe { SetActiveWindow(child_hwnd) };
                // SAFETY: Validated `child_hwnd`.
                let _ = unsafe { SetFocus(Some(child_hwnd)) };
                if attached {
                    // SAFETY: Releases the temporary thread input attachment immediately.
                    let _ = unsafe { AttachThreadInput(fg_tid, cur_tid, false) };
                }
            }
        }
    }
}
