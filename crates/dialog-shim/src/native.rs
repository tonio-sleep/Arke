// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Direct loader for Windows' genuine Common Item Dialog implementation inside
//! `%SystemRoot%\System32\comdlg32.dll`.
//!
//! Because our shim is registered under `HKCU\Software\Classes\CLSID\...`, calling
//! `CoCreateInstance` would recurse back into our own DLL. Instead, we load `comdlg32.dll`
//! directly from `System32` (`LOAD_LIBRARY_SEARCH_SYSTEM32`), verify its `HMODULE` is not our
//! own DLL, and invoke its `DllGetClassObject` directly.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, E_FAIL, HMODULE};
use windows::Win32::System::Com::IClassFactory;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{GUID, HRESULT, Interface as _, Result, s, w};

/// Signature of a COM in-proc DLL's `DllGetClassObject`.
type DllGetClassObjectFn =
    unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

/// Our own DLL's `HMODULE`, stored in `DllMain` to guarantee we can never recurse into ourselves.
static OWN_MODULE: AtomicIsize = AtomicIsize::new(0);

/// Cached `DllGetClassObject` function pointer from System32's `comdlg32.dll`.
static NATIVE_FACTORY_FN: OnceLock<Option<DllGetClassObjectFn>> = OnceLock::new();

/// Records this DLL's `HMODULE` from `DllMain`.
pub(crate) fn set_own_module(hmodule: HMODULE) {
    OWN_MODULE.store(hmodule.0 as isize, Ordering::Release);
}

fn load_native_fn() -> Option<DllGetClassObjectFn> {
    *NATIVE_FACTORY_FN.get_or_init(|| {
        // SAFETY: Loading Windows' own comdlg32.dll exclusively from System32 prevents DLL
        // search-order hijacking and never hits HKCU COM registration.
        let module =
            unsafe { LoadLibraryExW(w!("comdlg32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .ok()?;
        let own = OWN_MODULE.load(Ordering::Acquire);
        if own != 0 && module.0 as isize == own {
            return None;
        }
        // SAFETY: `module` is a valid loaded library handle; symbol name is NUL-terminated ASCII.
        let proc = unsafe { GetProcAddress(module, s!("DllGetClassObject")) }?;
        // SAFETY: `comdlg32!DllGetClassObject` has the standard COM `DllGetClassObject` ABI.
        Some(unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, DllGetClassObjectFn>(proc)
        })
    })
}

/// Forwards `DllGetClassObject` directly to Windows' genuine `comdlg32.dll`.
///
/// # Safety
/// `rclsid`, `riid`, and `ppv` must satisfy the standard COM `DllGetClassObject` pointer contract.
pub(crate) unsafe fn get_class_object(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    let Some(func) = load_native_fn() else {
        return CLASS_E_CLASSNOTAVAILABLE;
    };
    // SAFETY: Caller upholds the COM `DllGetClassObject` pointer contract.
    unsafe { func(rclsid, riid, ppv) }
}

/// Instantiates a genuine native Windows COM dialog object (`IFileOpenDialog` or `IFileSaveDialog`)
/// directly from `comdlg32.dll` without re-entering HKCU COM registration.
pub(crate) fn create_instance<T: windows::core::Interface>(clsid: &GUID) -> Result<T> {
    let Some(func) = load_native_fn() else {
        return Err(E_FAIL.into());
    };
    let mut factory_raw: *mut c_void = std::ptr::null_mut();
    // SAFETY: `clsid`, `IClassFactory::IID`, and `factory_raw` are valid pointers for the call.
    let hr = unsafe { func(clsid, &IClassFactory::IID, &raw mut factory_raw) };
    hr.ok()?;
    if factory_raw.is_null() {
        return Err(E_FAIL.into());
    }
    // SAFETY: `DllGetClassObject` succeeded and handed us an owned `IClassFactory` reference.
    let factory = unsafe { IClassFactory::from_raw(factory_raw) };
    // SAFETY: Standard `IClassFactory::CreateInstance` for an unaggregated object.
    unsafe { factory.CreateInstance(None) }
}
