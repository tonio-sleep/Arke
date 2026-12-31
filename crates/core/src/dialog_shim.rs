// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Per-user (`HKCU`) COM registration for the Windows Common Item Dialog shim
//! (`arke_dialog_shim.dll`).
//!
//! Registers ONLY under `HKCU\Software\Classes\CLSID\{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}`
//! (`CLSID_FileOpenDialog`) and `HKCU\Software\Classes\CLSID\{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}`
//! (`CLSID_FileSaveDialog`), never touching `HKLM` or system files. Everything goes through
//! [`Registry`], so every state transition is unit-tested in memory and 100% reversible.

use std::path::{Path, PathBuf};

pub use arke_picker_proto::{
    CLSID_FILE_OPEN_DIALOG, CLSID_FILE_SAVE_DIALOG, DEFAULT_EXCLUDED_PROCESSES, DIALOG_CLSIDS,
    DialogShimConfig, EXCLUDE_LIST_FILE, KILL_SWITCH_ENV, KILL_SWITCH_FILE, LAST_DIRS_FILE,
    PICKER_HOST_ARG, PickerFilter, PickerMode, PickerReply, PickerRequest, SHIM_CONFIG_FILE,
    SHIM_DLL_NAME, SHIM_LOG_FILE, SHIM_OWNER_VALUE, env_kill_switch_active, is_process_excluded,
    parse_exclude_list,
};

use crate::folder_handler::{CLASSES, Error, REG_SZ, RegValue, Registry};

/// Threading model of the standard Windows Common Item Dialog COM objects.
const THREADING_MODEL: &str = "Apartment";

/// Registry subkey under `HKCU` for one Common Item Dialog CLSID.
pub fn clsid_key(clsid: &str) -> String {
    format!(r"{CLASSES}\CLSID\{clsid}")
}

/// Registry subkey under `HKCU` for one Common Item Dialog `InProcServer32`.
pub fn inproc_key(clsid: &str) -> String {
    format!(r"{CLASSES}\CLSID\{clsid}\InProcServer32")
}

/// Friendly descriptions written on the HKCU CLSID keys.
const fn clsid_label(clsid: &str) -> &'static str {
    if clsid.as_bytes()[1] == b'D' {
        "Arke File Open Dialog Shim"
    } else {
        "Arke File Save Dialog Shim"
    }
}

/// Encodes a Rust string as a NUL-terminated UTF-16LE `REG_SZ` value.
fn reg_sz(text: &str) -> RegValue {
    let mut bytes = Vec::with_capacity((text.len() + 1) * 2);
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes.extend_from_slice(&0u16.to_le_bytes());
    RegValue {
        kind: REG_SZ,
        data: bytes,
    }
}

/// Decodes a `REG_SZ` value back into a Rust string (trimming trailing NULs).
fn decode_reg_sz(value: &RegValue) -> Option<String> {
    if value.kind != REG_SZ || !value.data.len().is_multiple_of(2) {
        return None;
    }
    let mut units: Vec<u16> = value
        .data
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    Some(String::from_utf16_lossy(&units))
}

/// Validates that `shim_dll` is a safe absolute `.dll` path without embedded quotes.
pub fn validate_shim_dll(shim_dll: &Path) -> Result<String, Error> {
    let text = shim_dll.to_string_lossy();
    let trimmed = text.trim();
    let looks_windows_abs = trimmed.len() >= 3
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':'
        && matches!(trimmed.as_bytes()[2], b'\\' | b'/');
    let abs = shim_dll.is_absolute() || looks_windows_abs;
    let is_dll = shim_dll
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"));
    if !abs || !is_dll || trimmed.contains('"') || trimmed.contains('\0') {
        return Err(Error::NotAnExe(trimmed.to_owned()));
    }
    Ok(trimmed.to_owned())
}

/// Status of one Common Item Dialog CLSID in `HKCU\Software\Classes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClsidStatus {
    /// CLSID string (`{DC1C5A9C-...}` or `{C0B4E2F3-...}`).
    pub clsid: &'static str,
    /// Registered `InProcServer32` DLL path in HKCU, if any.
    pub dll_path: Option<PathBuf>,
    /// `ThreadingModel` value in HKCU, if any.
    pub threading_model: Option<String>,
    /// Whether the Arke ownership marker (`ArkeDialogShim = "1"`) is present.
    pub owned_by_arke: bool,
}

/// Combined HKCU registration status of both Open and Save Common Item Dialog CLSIDs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShimRegStatus {
    /// Status of `CLSID_FileOpenDialog`.
    pub open: ClsidStatus,
    /// Status of `CLSID_FileSaveDialog`.
    pub save: ClsidStatus,
}

impl ShimRegStatus {
    /// `true` when both Open and Save CLSIDs are registered and owned by Arke.
    pub const fn is_enabled(&self) -> bool {
        self.open.owned_by_arke
            && self.save.owned_by_arke
            && self.open.dll_path.is_some()
            && self.save.dll_path.is_some()
    }

    /// `true` when either CLSID has an Arke entry in HKCU.
    pub const fn any_registered(&self) -> bool {
        self.open.owned_by_arke || self.save.owned_by_arke
    }
}

/// Registers `shim_dll` as the per-user (`HKCU`) COM in-proc server for both `CLSID_FileOpenDialog`
/// and `CLSID_FileSaveDialog`. Idempotent: repeating updates the DLL path in place.
pub fn register(reg: &dyn Registry, shim_dll: &Path) -> Result<(), Error> {
    let dll = validate_shim_dll(shim_dll)?;
    for clsid in DIALOG_CLSIDS {
        let root = clsid_key(clsid);
        let inproc = inproc_key(clsid);
        reg.write(&root, "", &reg_sz(clsid_label(clsid)))?;
        reg.write(&root, SHIM_OWNER_VALUE, &reg_sz("1"))?;
        reg.write(&inproc, "", &reg_sz(&dll))?;
        reg.write(&inproc, "ThreadingModel", &reg_sz(THREADING_MODEL))?;
        reg.write(&inproc, SHIM_OWNER_VALUE, &reg_sz("1"))?;
    }
    Ok(())
}

/// Unregisters the per-user (`HKCU`) COM in-proc server entries for both Common Item Dialog CLSIDs
/// and deletes the keys if empty, restoring native Windows dialogs immediately.
///
/// Only removes keys/values written by Arke (or pointing to `arke_dialog_shim.dll`), so unrelated
/// entries are never clobbered. Idempotent and safe to call even when already disabled.
pub fn unregister(reg: &dyn Registry) -> Result<bool, Error> {
    let mut removed_any = false;
    for clsid in DIALOG_CLSIDS {
        let root = clsid_key(clsid);
        let inproc = inproc_key(clsid);
        let owned = is_owned(reg, &inproc)? || is_owned(reg, &root)?;
        if !owned {
            continue;
        }
        removed_any = true;
        reg.delete_value(&inproc, "")?;
        reg.delete_value(&inproc, "ThreadingModel")?;
        reg.delete_value(&inproc, SHIM_OWNER_VALUE)?;
        let _ = reg.delete_key_if_empty(&inproc)?;
        reg.delete_value(&root, "")?;
        reg.delete_value(&root, SHIM_OWNER_VALUE)?;
        let _ = reg.delete_key_if_empty(&root)?;
    }
    Ok(removed_any)
}

/// Reads the current HKCU COM registration status for both Common Item Dialog CLSIDs.
pub fn status(reg: &dyn Registry) -> Result<ShimRegStatus, Error> {
    Ok(ShimRegStatus {
        open: read_clsid_status(reg, CLSID_FILE_OPEN_DIALOG)?,
        save: read_clsid_status(reg, CLSID_FILE_SAVE_DIALOG)?,
    })
}

fn read_clsid_status(reg: &dyn Registry, clsid: &'static str) -> Result<ClsidStatus, Error> {
    let inproc = inproc_key(clsid);
    let dll_path = reg
        .read(&inproc, "")?
        .as_ref()
        .and_then(decode_reg_sz)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let threading_model = reg
        .read(&inproc, "ThreadingModel")?
        .as_ref()
        .and_then(decode_reg_sz)
        .filter(|s| !s.is_empty());
    let owned_by_arke = is_owned(reg, &inproc)?;
    Ok(ClsidStatus {
        clsid,
        dll_path,
        threading_model,
        owned_by_arke,
    })
}

fn is_owned(reg: &dyn Registry, key: &str) -> Result<bool, Error> {
    if reg
        .read(key, SHIM_OWNER_VALUE)?
        .as_ref()
        .and_then(decode_reg_sz)
        .is_some_and(|v| v == "1")
    {
        return Ok(true);
    }
    Ok(reg
        .read(key, "")?
        .as_ref()
        .and_then(decode_reg_sz)
        .is_some_and(|v| v.to_ascii_lowercase().ends_with(SHIM_DLL_NAME)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder_handler::MemoryRegistry;

    #[test]
    fn register_status_and_unregister_cleanly() {
        let reg = MemoryRegistry::default();
        let dll = Path::new(r"C:\Users\alice\AppData\Local\Arke\arke_dialog_shim.dll");

        let before = status(&reg).unwrap();
        assert!(!before.is_enabled());
        assert!(!before.any_registered());

        register(&reg, dll).unwrap();
        let active = status(&reg).unwrap();
        assert!(active.is_enabled());
        assert_eq!(active.open.dll_path.as_deref(), Some(dll));
        assert_eq!(active.save.dll_path.as_deref(), Some(dll));
        assert_eq!(active.open.threading_model.as_deref(), Some("Apartment"));
        assert_eq!(active.save.threading_model.as_deref(), Some("Apartment"));

        // Repeating register is idempotent.
        register(&reg, dll).unwrap();
        assert!(status(&reg).unwrap().is_enabled());

        // Disabling removes everything cleanly.
        assert!(unregister(&reg).unwrap());
        let after = status(&reg).unwrap();
        assert!(!after.is_enabled());
        assert!(!after.any_registered());
        assert!(!reg.key_exists(&clsid_key(CLSID_FILE_OPEN_DIALOG)).unwrap());
        assert!(!reg.key_exists(&clsid_key(CLSID_FILE_SAVE_DIALOG)).unwrap());

        // Repeating unregister is a safe no-op.
        assert!(!unregister(&reg).unwrap());
    }

    #[test]
    fn refuses_bad_dll_paths() {
        let reg = MemoryRegistry::default();
        assert!(register(&reg, Path::new("relative.dll")).is_err());
        assert!(register(&reg, Path::new(r"C:\Arke\arke.exe")).is_err());
        assert!(register(&reg, Path::new(r#"C:\Arke\"bad".dll"#)).is_err());
        assert!(!status(&reg).unwrap().any_registered());
    }
}
