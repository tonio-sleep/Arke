// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Conversions between Rust [`PathBuf`] values and genuine Windows Shell COM objects
//! ([`IShellItem`] and [`IShellItemArray`]), including non-existent target paths chosen in
//! `IFileSaveDialog` via `STR_FILE_SYS_BIND_DATA` ([`IFileSystemBindData`]).
#![expect(
    clippy::inline_always,
    clippy::ref_as_ptr,
    reason = "The code `windows::core::implement` generates trips these pedantic lints"
)]

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};

use parking_lot::Mutex;
use windows::Win32::Foundation::{E_FAIL, E_OUTOFMEMORY, E_POINTER};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, WIN32_FIND_DATAW,
};
use windows::Win32::System::Com::{CoTaskMemAlloc, CoTaskMemFree, CreateBindCtx};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    IFileSystemBindData, IFileSystemBindData_Impl, IShellItem, IShellItemArray,
    SHCreateItemFromParsingName, SHCreateShellItemArrayFromIDLists, SHGetIDListFromObject,
    SIGDN_FILESYSPATH, STR_FILE_SYS_BIND_DATA,
};
use windows::core::{HSTRING, IUnknown, Interface as _, PCWSTR, PWSTR, Result, implement};

/// Extracts the file-system path of an [`IShellItem`], or `None` if the item is a virtual Shell
/// namespace object (such as Control Panel or Network) that has no filesystem path.
pub(crate) fn item_fs_path(item: &IShellItem) -> Option<PathBuf> {
    // SAFETY: `item` is a valid COM interface pointer; `GetDisplayName` allocates with CoTaskMem.
    let raw = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.ok()?;
    // SAFETY: `raw` is a NUL-terminated UTF-16 string allocated by the shell.
    let path = PathBuf::from(OsString::from_wide(unsafe { raw.as_wide() }));
    // SAFETY: `raw` was allocated with CoTaskMemAlloc and is freed once here.
    unsafe { CoTaskMemFree(Some(raw.0 as *const _)) };
    (!path.as_os_str().is_empty()).then_some(path)
}

/// Converts a `PCWSTR` pointer into a Rust `String`, returning `None` if null or empty.
///
/// # Safety
/// If non-null, `ptr` must point to a valid NUL-terminated UTF-16 string.
pub(crate) unsafe fn pcwstr_to_string(ptr: PCWSTR) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `ptr` is a valid NUL-terminated UTF-16 string.
    let text = unsafe { ptr.to_string() }.ok()?;
    (!text.is_empty()).then_some(text)
}

/// Allocates a `CoTaskMemAlloc`-owned NUL-terminated UTF-16 string (`PWSTR`) suitable for
/// returning from `IFileDialog::GetFileName`.
pub(crate) fn alloc_co_task_pwstr(text: &str) -> Result<PWSTR> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let byte_len = (units.len() + 1) * size_of::<u16>();
    // SAFETY: Plain `CoTaskMemAlloc` for `byte_len` bytes.
    let mem = unsafe { CoTaskMemAlloc(byte_len) }.cast::<u16>();
    if mem.is_null() {
        return Err(E_OUTOFMEMORY.into());
    }
    // SAFETY: `mem` has room for `units.len() + 1` `u16` elements.
    unsafe { std::ptr::copy_nonoverlapping(units.as_ptr(), mem, units.len()) };
    // SAFETY: `units.len()` is within the allocated `units.len() + 1` buffer.
    let nul = unsafe { mem.add(units.len()) };
    // SAFETY: Writing the NUL terminator at the end of the allocated buffer.
    unsafe { *nul = 0 };
    Ok(PWSTR(mem))
}

#[implement(IFileSystemBindData)]
struct SimpleBindData {
    data: Mutex<WIN32_FIND_DATAW>,
}

impl IFileSystemBindData_Impl for SimpleBindData_Impl {
    fn SetFindData(&self, pfd: *const WIN32_FIND_DATAW) -> Result<()> {
        if pfd.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: Checked non-null; valid `WIN32_FIND_DATAW` for the duration of the call.
        let val = unsafe { *pfd };
        *self.data.lock() = val;
        Ok(())
    }

    fn GetFindData(&self, pfd: *mut WIN32_FIND_DATAW) -> Result<()> {
        if pfd.is_null() {
            return Err(E_POINTER.into());
        }
        let val = *self.data.lock();
        // SAFETY: Checked non-null; caller owns output buffer.
        unsafe { *pfd = val };
        Ok(())
    }
}

/// Creates a genuine Windows [`IShellItem`] for `path`.
///
/// For paths that already exist on disk, calls `SHCreateItemFromParsingName` directly. For paths
/// that do not yet exist (e.g. a new file chosen in `IFileSaveDialog`), attaches an
/// [`IFileSystemBindData`] bind context (`STR_FILE_SYS_BIND_DATA`) so Windows constructs a valid
/// filesystem `IShellItem` anyway.
pub(crate) fn shell_item_from_path(path: &Path, is_folder: bool) -> Result<IShellItem> {
    let wide = HSTRING::from(path.as_os_str());
    // SAFETY: `wide` is NUL-terminated and outlives the call.
    if let Ok(item) = unsafe { SHCreateItemFromParsingName::<_, _, IShellItem>(&wide, None) } {
        return Ok(item);
    }
    // SAFETY: `CreateBindCtx(0)` allocates a standard COM bind context.
    let bind_ctx = unsafe { CreateBindCtx(0) }?;
    let fd = WIN32_FIND_DATAW {
        dwFileAttributes: if is_folder {
            FILE_ATTRIBUTE_DIRECTORY.0
        } else {
            FILE_ATTRIBUTE_NORMAL.0
        },
        ..Default::default()
    };
    let bind_data: IFileSystemBindData = SimpleBindData {
        data: Mutex::new(fd),
    }
    .into();
    let bind_unk: IUnknown = bind_data.cast()?;
    // SAFETY: `STR_FILE_SYS_BIND_DATA` is a constant wide string; `bind_unk` is valid.
    unsafe { bind_ctx.RegisterObjectParam(STR_FILE_SYS_BIND_DATA, &bind_unk) }?;
    // SAFETY: `wide` and `bind_ctx` are valid for the duration of the call.
    unsafe { SHCreateItemFromParsingName(&wide, Some(&bind_ctx)) }
}

/// Builds a genuine Windows [`IShellItemArray`] containing `items`.
pub(crate) fn shell_item_array_from_items(items: &[IShellItem]) -> Result<IShellItemArray> {
    if items.is_empty() {
        return Err(E_FAIL.into());
    }
    let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(items.len());
    let mut const_pidls: Vec<*const ITEMIDLIST> = Vec::with_capacity(items.len());
    for item in items {
        // SAFETY: `item` is a valid `IShellItem`; returned PIDL is owned and freed below.
        let pidl = unsafe { SHGetIDListFromObject(item) };
        match pidl {
            Ok(ptr) => {
                pidls.push(ptr);
                const_pidls.push(ptr.cast_const());
            }
            Err(err) => {
                for p in pidls {
                    // SAFETY: Each PIDL was allocated by `SHGetIDListFromObject` via CoTaskMem.
                    unsafe { CoTaskMemFree(Some(p.cast())) };
                }
                return Err(err);
            }
        }
    }
    // SAFETY: `const_pidls` holds valid absolute PIDL pointers for the duration of the call.
    let result = unsafe { SHCreateShellItemArrayFromIDLists(&const_pidls) };
    for p in pidls {
        // SAFETY: Each PIDL was allocated by `SHGetIDListFromObject` via CoTaskMem.
        unsafe { CoTaskMemFree(Some(p.cast())) };
    }
    result
}
