// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Thin Windows COM in-proc server DLL (`arke_dialog_shim.dll`) for `CLSID_FileOpenDialog` and
//! `CLSID_FileSaveDialog` registered per-user under `HKCU\Software\Classes\CLSID`.
//!
//! Safety guarantees:
//! - Pure per-user (`HKCU`) COM registration; never modifies `HKLM` or system files.
//! - Instant kill switches: `ARKE_NATIVE_DIALOG=1`, `%LOCALAPPDATA%\Arke\dialog-shim.disabled`,
//!   `dialog-shim.json` `enabled: false`, Shift key held when opening a dialog, built-in + user
//!   process exclusion lists, and a 3-failure per-process circuit breaker.
//! - Transparent fallback to `%SystemRoot%\System32\comdlg32.dll` (`LOAD_LIBRARY_SEARCH_SYSTEM32`)
//!   on any error, missing `arke.exe`, or unsupported COM feature (`IFileDialogCustomize`,
//!   non-filesystem namespaces, property collectors).
#![cfg_attr(
    windows,
    expect(
        clippy::inline_always,
        clippy::ref_as_ptr,
        reason = "The code `windows::core::implement` generates trips these pedantic lints"
    )
)]

pub mod state;

#[cfg(windows)]
mod dialog;
#[cfg(windows)]
mod ipc;
#[cfg(windows)]
mod items;
#[cfg(windows)]
mod log_file;
#[cfg(windows)]
mod native;

#[cfg(windows)]
use std::ffi::c_void;
#[cfg(windows)]
use std::path::PathBuf;
#[cfg(windows)]
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

#[cfg(windows)]
use arke_picker_proto::{
    DialogShimConfig, EXCLUDE_LIST_FILE, KILL_SWITCH_ENV, KILL_SWITCH_FILE, SHIM_CONFIG_FILE,
    env_kill_switch_active, is_process_excluded, parse_exclude_list,
};
#[cfg(windows)]
use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_POINTER, HMODULE, S_FALSE, S_OK,
};
#[cfg(windows)]
use windows::Win32::System::Com::{IClassFactory, IClassFactory_Impl};
#[cfg(windows)]
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
#[cfg(windows)]
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
#[cfg(windows)]
use windows::Win32::UI::Shell::{FileOpenDialog, FileSaveDialog, IFileOpenDialog, IFileSaveDialog};
#[cfg(windows)]
use windows::core::{BOOL, GUID, HRESULT, IUnknown, Interface as _, Ref, Result, implement};

#[cfg(windows)]
use crate::dialog::{ArkeOpenDialog, ArkeSaveDialog};
#[cfg(windows)]
use crate::state::DialogKind;

/// Consecutive unexpected IPC failures before tripping the per-process fallback circuit breaker.
#[cfg(windows)]
const CIRCUIT_BREAKER_LIMIT: u32 = 3;

#[cfg(windows)]
static ACTIVE_OBJECTS: AtomicUsize = AtomicUsize::new(0);
#[cfg(windows)]
static SERVER_LOCKS: AtomicUsize = AtomicUsize::new(0);
#[cfg(windows)]
static CONSECUTIVE_FAILURES: AtomicU32 = AtomicU32::new(0);

#[cfg(windows)]
pub(crate) fn note_object_created() {
    ACTIVE_OBJECTS.fetch_add(1, Ordering::Relaxed);
}

#[cfg(windows)]
pub(crate) fn note_object_dropped() {
    ACTIVE_OBJECTS.fetch_sub(1, Ordering::Relaxed);
}

#[cfg(windows)]
pub(crate) fn record_success() {
    CONSECUTIVE_FAILURES.store(0, Ordering::Relaxed);
}

#[cfg(windows)]
pub(crate) fn record_failure() {
    CONSECUTIVE_FAILURES.fetch_add(1, Ordering::Relaxed);
}

#[cfg(windows)]
pub(crate) fn current_process_name() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "unknown.exe".to_owned())
}

#[cfg(windows)]
fn read_config() -> Option<DialogShimConfig> {
    let path = log_file::data_dir()?.join(SHIM_CONFIG_FILE);
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<DialogShimConfig>(&text).ok()
}

#[cfg(windows)]
pub(crate) fn resolve_arke_exe() -> Option<PathBuf> {
    let cfg = read_config()?;
    if !cfg.enabled {
        return None;
    }
    cfg.arke_exe.is_file().then_some(cfg.arke_exe)
}

/// Checks all live safety switches. Returns `Some(reason)` when this call must transparently use
/// the native Windows Common Item Dialog instead of Arke Picker.
#[cfg(windows)]
pub(crate) fn runtime_bypass_reason() -> Option<String> {
    if env_kill_switch_active(std::env::var(KILL_SWITCH_ENV).ok().as_deref()) {
        return Some(format!("env-{KILL_SWITCH_ENV}"));
    }
    if CONSECUTIVE_FAILURES.load(Ordering::Relaxed) >= CIRCUIT_BREAKER_LIMIT {
        return Some("circuit-breaker".to_owned());
    }
    // SAFETY: Plain Win32 key state query; high bit indicates Shift is currently held.
    if (unsafe { GetAsyncKeyState(i32::from(VK_SHIFT.0)) } & (1i16 << 15)) != 0 {
        return Some("shift-bypass".to_owned());
    }
    if let Some(dir) = log_file::data_dir() {
        if dir.join(KILL_SWITCH_FILE).exists() {
            return Some("file-kill-switch".to_owned());
        }
        let extra = std::fs::read_to_string(dir.join(EXCLUDE_LIST_FILE))
            .map_or_default(|text| parse_exclude_list(&text));
        let proc_name = current_process_name();
        if is_process_excluded(&proc_name, &extra) {
            return Some(format!("excluded-process:{proc_name}"));
        }
    }
    let Some(cfg) = read_config() else {
        return Some("missing-config".to_owned());
    };
    if !cfg.enabled {
        return Some("config-disabled".to_owned());
    }
    if !cfg.arke_exe.is_file() {
        return Some("arke-exe-missing".to_owned());
    }
    None
}

#[cfg(windows)]
#[implement(IClassFactory)]
struct ShimClassFactory {
    kind: DialogKind,
}

#[cfg(windows)]
impl Drop for ShimClassFactory {
    fn drop(&mut self) {
        note_object_dropped();
    }
}

#[cfg(windows)]
impl IClassFactory_Impl for ShimClassFactory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Ref<'_, IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> Result<()> {
        if ppvobject.is_null() || riid.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: Checked non-null output pointer; initialize to null per COM rules.
        unsafe { *ppvobject = std::ptr::null_mut() };
        if punkouter.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let unk: IUnknown = match self.kind {
            DialogKind::Open => {
                let dlg: IFileOpenDialog = ArkeOpenDialog::new().into();
                dlg.into()
            }
            DialogKind::Save => {
                let dlg: IFileSaveDialog = ArkeSaveDialog::new().into();
                dlg.into()
            }
        };
        // SAFETY: `riid` and `ppvobject` were verified non-null above.
        let hr = unsafe { unk.query(riid, ppvobject) };
        if hr.is_ok() {
            return Ok(());
        }
        // If the caller asks for an interface we do not implement, fall back directly to native.
        let clsid = match self.kind {
            DialogKind::Open => FileOpenDialog,
            DialogKind::Save => FileSaveDialog,
        };
        let native_unk: IUnknown = native::create_instance(&clsid)?;
        // SAFETY: Forwarding QI to genuine native object.
        unsafe { native_unk.query(riid, ppvobject) }.ok()
    }

    fn LockServer(&self, flock: BOOL) -> Result<()> {
        if flock.as_bool() {
            SERVER_LOCKS.fetch_add(1, Ordering::Relaxed);
        } else {
            SERVER_LOCKS.fetch_sub(1, Ordering::Relaxed);
        }
        Ok(())
    }
}

/// Standard Win32 DLL entry point. Does minimal lock-free work under loader lock.
#[cfg(windows)]
#[unsafe(no_mangle)]
pub extern "system" fn DllMain(hmodule: HMODULE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        native::set_own_module(hmodule);
    }
    BOOL(1)
}

/// Standard COM in-proc server export.
///
/// # Safety
/// Must be called by COM with valid `rclsid`, `riid`, and `ppv` pointers.
#[cfg(windows)]
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() || rclsid.is_null() || riid.is_null() {
        return E_POINTER;
    }
    // SAFETY: Verified non-null output pointer.
    unsafe { *ppv = std::ptr::null_mut() };
    // SAFETY: Verified non-null CLSID pointer.
    let clsid = unsafe { *rclsid };
    let kind = if clsid == FileOpenDialog {
        DialogKind::Open
    } else if clsid == FileSaveDialog {
        DialogKind::Save
    } else {
        return CLASS_E_CLASSNOTAVAILABLE;
    };

    // Fast bypass: if any kill switch, exclusion, or missing config is active, hand back the
    // genuine `comdlg32.dll` class factory directly with zero wrapper overhead.
    if let Some(reason) = runtime_bypass_reason() {
        let proc_name = current_process_name();
        log_file::write_line(
            &proc_name,
            &format!("bypass-factory kind={} reason={reason}", kind.name()),
        );
        // SAFETY: Caller upholds the `DllGetClassObject` pointer contract.
        return unsafe { native::get_class_object(rclsid, riid, ppv) };
    }

    note_object_created();
    let factory: IClassFactory = ShimClassFactory { kind }.into();
    // SAFETY: `riid` and `ppv` were checked non-null above.
    unsafe { factory.query(riid, ppv) }
}

/// Standard COM export allowing COM to unload the DLL when idle.
#[cfg(windows)]
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if ACTIVE_OBJECTS.load(Ordering::Relaxed) == 0 && SERVER_LOCKS.load(Ordering::Relaxed) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}
