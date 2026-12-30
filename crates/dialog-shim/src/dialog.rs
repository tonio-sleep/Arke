// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! COM implementations of `IFileOpenDialog` and `IFileSaveDialog` (plus `IFileDialog2` and
//! lazy-delegating `IFileDialogCustomize`) backed by Arke Picker with transparent fallback to
//! Windows' native `comdlg32.dll` Common Item Dialog on any unsupported feature or error.
#![expect(
    clippy::inline_always,
    clippy::ref_as_ptr,
    reason = "The code `windows::core::implement` generates trips these pedantic lints"
)]

use std::path::PathBuf;
use std::time::Instant;

use parking_lot::Mutex;
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_NOTIMPL, ERROR_CANCELLED, HWND, S_FALSE};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyDescriptionList, IPropertyStore};
use windows::Win32::UI::Shell::{
    CDCONTROLSTATEF, FDAP, FILEOPENDIALOGOPTIONS, FileOpenDialog, FileSaveDialog, IFileDialog,
    IFileDialog_Impl, IFileDialog2, IFileDialog2_Impl, IFileDialogCustomize,
    IFileDialogCustomize_Impl, IFileDialogEvents, IFileOpenDialog, IFileOpenDialog_Impl,
    IFileOperationProgressSink, IFileSaveDialog, IFileSaveDialog_Impl, IModalWindow_Impl,
    IShellItem, IShellItemArray, IShellItemFilter,
};
use windows::core::{
    BOOL, GUID, HSTRING, IUnknownImpl as _, Interface as _, PCWSTR, PWSTR, Ref, Result, implement,
};

use crate::items::{
    alloc_co_task_pwstr, item_fs_path, pcwstr_to_string, shell_item_array_from_items,
    shell_item_from_path,
};
use crate::state::{DialogKind, RecordedDialog};
use crate::{ipc, log_file, native, note_object_created, note_object_dropped};

/// Shared mutable inner state for both `ArkeOpenDialog` and `ArkeSaveDialog`.
struct Inner {
    recorded: RecordedDialog,
    /// Original `IShellItem` arguments kept verbatim for 100%-faithful replay on native fallback.
    raw_folder: Option<IShellItem>,
    raw_default_folder: Option<IShellItem>,
    raw_save_as_item: Option<IShellItem>,
    raw_places: Vec<(IShellItem, FDAP)>,
    raw_client_guid: Option<GUID>,
    events: Vec<(u32, IFileDialogEvents)>,
    next_cookie: u32,
    /// Results populated after a successful Arke Picker `Show()`.
    result_items: Vec<IShellItem>,
    final_folder: Option<IShellItem>,
    final_file_name: Option<String>,
    /// Lazy native `comdlg32.dll` delegate; once `Some`, ALL subsequent calls forward to it.
    native: Option<IFileDialog>,
}

impl Inner {
    const fn new(kind: DialogKind) -> Self {
        Self {
            recorded: RecordedDialog::new(kind),
            raw_folder: None,
            raw_default_folder: None,
            raw_save_as_item: None,
            raw_places: Vec::new(),
            raw_client_guid: None,
            events: Vec::new(),
            next_cookie: 1,
            result_items: Vec::new(),
            final_folder: None,
            final_file_name: None,
            native: None,
        }
    }

    const fn clsid(&self) -> GUID {
        match self.recorded.kind {
            DialogKind::Open => FileOpenDialog,
            DialogKind::Save => FileSaveDialog,
        }
    }

    /// Instantiates the genuine native Windows Common Item Dialog from `comdlg32.dll` and replays
    /// every property, filter, folder, place, and event sink recorded so far.
    fn ensure_native(&mut self, reason: &str) -> Result<IFileDialog> {
        if let Some(existing) = &self.native {
            return Ok(existing.clone());
        }
        let proc_name = crate::current_process_name();
        log_file::write_line(
            &proc_name,
            &format!(
                "fallback kind={} reason={reason}",
                self.recorded.kind.name()
            ),
        );
        let dialog: IFileDialog = native::create_instance(&self.clsid())?;
        // Replay recorded properties onto the native dialog (ignoring non-fatal setter errors).
        // SAFETY: `dialog` is a freshly created valid `IFileDialog` COM interface.
        let _ = unsafe { dialog.SetOptions(FILEOPENDIALOGOPTIONS(self.recorded.options)) };
        if let Some(guid) = self.raw_client_guid {
            // SAFETY: Valid COM call with stack GUID reference.
            let _ = unsafe { dialog.SetClientGuid(&raw const guid) };
        }
        if !self.recorded.filters.is_empty() {
            let wide_pairs: Vec<(HSTRING, HSTRING)> = self
                .recorded
                .filters
                .iter()
                .map(|(n, s)| (HSTRING::from(n.as_str()), HSTRING::from(s.as_str())))
                .collect();
            let specs: Vec<COMDLG_FILTERSPEC> = wide_pairs
                .iter()
                .map(|(n, s)| COMDLG_FILTERSPEC {
                    pszName: PCWSTR(n.as_ptr()),
                    pszSpec: PCWSTR(s.as_ptr()),
                })
                .collect();
            // SAFETY: `wide_pairs` outlives `specs` and the `SetFileTypes` call.
            let _ = unsafe { dialog.SetFileTypes(&specs) };
            // SAFETY: Valid 1-based filter index replay.
            let _ = unsafe { dialog.SetFileTypeIndex(self.recorded.filter_index.max(1)) };
        }
        if let Some(title) = &self.recorded.title {
            let w = HSTRING::from(title.as_str());
            // SAFETY: Valid NUL-terminated HSTRING.
            let _ = unsafe { dialog.SetTitle(&w) };
        }
        if let Some(ok) = &self.recorded.ok_label {
            let w = HSTRING::from(ok.as_str());
            // SAFETY: Valid NUL-terminated HSTRING.
            let _ = unsafe { dialog.SetOkButtonLabel(&w) };
        }
        if let Some(cancel) = &self.recorded.cancel_label
            && let Ok(dlg2) = dialog.cast::<IFileDialog2>()
        {
            let w = HSTRING::from(cancel.as_str());
            // SAFETY: Valid NUL-terminated HSTRING.
            let _ = unsafe { dlg2.SetCancelButtonLabel(&w) };
        }
        if let Some(label) = &self.recorded.file_name_label {
            let w = HSTRING::from(label.as_str());
            // SAFETY: Valid NUL-terminated HSTRING.
            let _ = unsafe { dialog.SetFileNameLabel(&w) };
        }
        if let Some(ext) = &self.recorded.default_extension {
            let w = HSTRING::from(ext.as_str());
            // SAFETY: Valid NUL-terminated HSTRING.
            let _ = unsafe { dialog.SetDefaultExtension(&w) };
        }
        if let Some(name) = &self.recorded.file_name {
            let w = HSTRING::from(name.as_str());
            // SAFETY: Valid NUL-terminated HSTRING.
            let _ = unsafe { dialog.SetFileName(&w) };
        }
        if let Some(item) = &self.raw_save_as_item
            && let Ok(save) = dialog.cast::<IFileSaveDialog>()
        {
            // SAFETY: Valid IShellItem replay.
            let _ = unsafe { save.SetSaveAsItem(item) };
        }
        if let Some(folder) = &self.raw_default_folder {
            // SAFETY: Valid IShellItem replay.
            let _ = unsafe { dialog.SetDefaultFolder(folder) };
        }
        if let Some(folder) = &self.raw_folder {
            // SAFETY: Valid IShellItem replay.
            let _ = unsafe { dialog.SetFolder(folder) };
        }
        for (place, fdap) in &self.raw_places {
            // SAFETY: Valid IShellItem replay.
            let _ = unsafe { dialog.AddPlace(place, *fdap) };
        }
        for (_, sink) in &self.events {
            // SAFETY: Valid IFileDialogEvents replay.
            let _ = unsafe { dialog.Advise(sink) };
        }
        self.native = Some(dialog.clone());
        Ok(dialog)
    }

    fn ensure_native_customize(&mut self, reason: &str) -> Result<IFileDialogCustomize> {
        let dialog = self.ensure_native(reason)?;
        dialog.cast::<IFileDialogCustomize>()
    }
}

fn lock_inner(mutex: &Mutex<Inner>) -> parking_lot::MutexGuard<'_, Inner> {
    mutex.lock()
}

fn native_if_delegated(mutex: &Mutex<Inner>) -> Option<IFileDialog> {
    mutex.lock().native.clone()
}

/// Core `Show(hwnd_owner)` flow shared by both `ArkeOpenDialog` and `ArkeSaveDialog`.
#[expect(
    clippy::too_many_lines,
    reason = "Full modal Show lifecycle (bypass check, IPC, IShellItem building, events, fallback) reads clearest sequentially"
)]
fn run_show(mutex: &Mutex<Inner>, self_dialog: &IFileDialog, owner: HWND) -> Result<()> {
    let started = Instant::now();
    let proc_name = crate::current_process_name();

    // Step 1: Decide whether to use Arke Picker or transparently delegate to native.
    let (request, fallback_reason) = {
        let inner = lock_inner(mutex);
        if inner.native.is_some() {
            drop(inner);
            (None, Some("already-delegated-to-native".to_owned()))
        } else if let Some(reason) = &inner.recorded.fallback_reason {
            let reason = reason.clone();
            drop(inner);
            (None, Some(reason))
        } else if let Some(reason) = crate::runtime_bypass_reason() {
            drop(inner);
            (None, Some(reason))
        } else {
            let owner_raw = (!owner.0.is_null()).then_some(owner.0 as isize);
            let req = inner
                .recorded
                .to_picker_request(owner_raw, Some(proc_name.clone()));
            drop(inner);
            (Some(req), None)
        }
    };

    if let Some(reason) = fallback_reason {
        let native_dlg = {
            let mut inner = lock_inner(mutex);
            inner.ensure_native(&reason)?
        };
        // SAFETY: Valid native `IFileDialog`; `Show` returns `ERROR_CANCELLED` on cancel.
        return unsafe { native_dlg.Show((!owner.0.is_null()).then_some(owner)) };
    }

    let Some(request) = request else {
        return Err(E_FAIL.into());
    };
    let Some(arke_exe) = crate::resolve_arke_exe() else {
        let native_dlg = {
            let mut inner = lock_inner(mutex);
            inner.ensure_native("arke-exe-missing")?
        };
        // SAFETY: Valid native `IFileDialog` fallback.
        return unsafe { native_dlg.Show((!owner.0.is_null()).then_some(owner)) };
    };

    log_file::write_line(
        &proc_name,
        &format!(
            "show kind={:?} mode={:?} multi={} filters={} start={:?}",
            request.mode,
            request.mode,
            request.multiple,
            request.filters.len(),
            request.start_dir
        ),
    );

    // Step 2: Run Arke Picker modally over IPC.
    match ipc::run_picker(&arke_exe, &request, owner) {
        Ok(reply) if reply.ok && !reply.paths.is_empty() => {
            let is_folder = request.mode.is_folder();
            let mut built = Vec::with_capacity(reply.paths.len());
            for path in &reply.paths {
                match shell_item_from_path(path, is_folder) {
                    Ok(item) => built.push(item),
                    Err(err) => {
                        let reason = format!("shell-item-build-failed: {err}");
                        let native_dlg = {
                            let mut inner = lock_inner(mutex);
                            inner.ensure_native(&reason)?
                        };
                        // SAFETY: Valid native `IFileDialog` fallback.
                        return unsafe { native_dlg.Show((!owner.0.is_null()).then_some(owner)) };
                    }
                }
            }
            let final_folder = reply
                .folder
                .as_deref()
                .or_else(|| reply.paths.first().and_then(|p| p.parent()))
                .and_then(|p| shell_item_from_path(p, true).ok());
            let final_name = reply
                .paths
                .first()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned());

            let events_snapshot: Vec<IFileDialogEvents> = {
                let mut inner = lock_inner(mutex);
                inner.result_items = built;
                inner.final_folder = final_folder;
                inner.final_file_name = final_name;
                inner.recorded.filter_index = u32::try_from(reply.filter_index.max(1)).unwrap_or(1);
                inner.events.iter().map(|(_, e)| e.clone()).collect()
            };

            // Notify any advised `IFileDialogEvents::OnFileOk` callbacks.
            for sink in events_snapshot {
                // SAFETY: Valid advised COM event sink.
                if let Err(err) = unsafe { sink.OnFileOk(self_dialog) }
                    && err.code() == S_FALSE
                {
                    // Host rejected the chosen file in OnFileOk; fall back cleanly to native.
                    let native_dlg = {
                        let mut inner = lock_inner(mutex);
                        inner.ensure_native("on-file-ok-rejected")?
                    };
                    // SAFETY: Valid native `IFileDialog` fallback.
                    return unsafe { native_dlg.Show((!owner.0.is_null()).then_some(owner)) };
                }
            }

            crate::record_success();
            log_file::write_line(
                &proc_name,
                &format!(
                    "ok paths={} filter={} ms={}",
                    reply.paths.len(),
                    reply.filter_index,
                    started.elapsed().as_millis()
                ),
            );
            Ok(())
        }
        Ok(reply) if reply.cancelled => {
            crate::record_success();
            log_file::write_line(
                &proc_name,
                &format!("cancelled ms={}", started.elapsed().as_millis()),
            );
            Err(ERROR_CANCELLED.into())
        }
        Ok(reply) => {
            let reason = reply
                .error
                .unwrap_or_else(|| "picker-requested-fallback".to_owned());
            if !reply.fallback {
                crate::record_failure();
            }
            let native_dlg = {
                let mut inner = lock_inner(mutex);
                inner.ensure_native(&reason)?
            };
            // SAFETY: Valid native `IFileDialog` fallback.
            unsafe { native_dlg.Show((!owner.0.is_null()).then_some(owner)) }
        }
        Err(err) => {
            crate::record_failure();
            let native_dlg = {
                let mut inner = lock_inner(mutex);
                inner.ensure_native(&format!("ipc-error: {err}"))?
            };
            // SAFETY: Valid native `IFileDialog` fallback.
            unsafe { native_dlg.Show((!owner.0.is_null()).then_some(owner)) }
        }
    }
}

/// Macro generating the shared `IModalWindow`, `IFileDialog`, `IFileDialog2`, and lazy
/// `IFileDialogCustomize` implementations for both `ArkeOpenDialog` and `ArkeSaveDialog`.
macro_rules! impl_common_dialog {
    ($struct_name:ident, $impl_name:ident) => {
        impl Drop for $struct_name {
            fn drop(&mut self) {
                note_object_dropped();
            }
        }

        impl IModalWindow_Impl for $impl_name {
            fn Show(&self, hwndowner: HWND) -> Result<()> {
                let self_dialog: IFileDialog =
                    self.as_interface::<IFileDialog2>().to_owned().cast()?;
                run_show(&self.inner, &self_dialog, hwndowner)
            }
        }

        impl IFileDialog_Impl for $impl_name {
            fn SetFileTypes(
                &self,
                cfiletypes: u32,
                rgfilterspec: *const COMDLG_FILTERSPEC,
            ) -> Result<()> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    let slice = if cfiletypes == 0 || rgfilterspec.is_null() {
                        &[]
                    } else {
                        // SAFETY: Caller passes valid `cfiletypes` filter specs.
                        unsafe { std::slice::from_raw_parts(rgfilterspec, cfiletypes as usize) }
                    };
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.SetFileTypes(slice) };
                }
                if cfiletypes > 0 && rgfilterspec.is_null() {
                    return Err(E_INVALIDARG.into());
                }
                let mut parsed = Vec::with_capacity(cfiletypes as usize);
                if cfiletypes > 0 {
                    let count = cfiletypes as usize;
                    // SAFETY: Caller guarantees `rgfilterspec` has `count` elements.
                    let slice = unsafe { std::slice::from_raw_parts(rgfilterspec, count) };
                    for spec in slice {
                        // SAFETY: Each spec carries valid NUL-terminated UTF-16 pointers.
                        let name = unsafe { pcwstr_to_string(spec.pszName) }.unwrap_or_default();
                        // SAFETY: Same as above.
                        let pat = unsafe { pcwstr_to_string(spec.pszSpec) }
                            .unwrap_or_else(|| "*.*".to_owned());
                        parsed.push((name, pat));
                    }
                }
                lock_inner(&self.inner).recorded.filters = parsed;
                Ok(())
            }

            fn SetFileTypeIndex(&self, ifiletype: u32) -> Result<()> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.SetFileTypeIndex(ifiletype) };
                }
                lock_inner(&self.inner).recorded.filter_index = ifiletype.max(1);
                Ok(())
            }

            fn GetFileTypeIndex(&self) -> Result<u32> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.GetFileTypeIndex() };
                }
                Ok(lock_inner(&self.inner).recorded.filter_index.max(1))
            }

            fn Advise(&self, pfde: Ref<'_, IFileDialogEvents>) -> Result<u32> {
                let Some(sink) = pfde.as_ref() else {
                    return Err(E_INVALIDARG.into());
                };
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.Advise(sink) };
                }
                let mut inner = lock_inner(&self.inner);
                let cookie = inner.next_cookie;
                inner.next_cookie = inner.next_cookie.wrapping_add(1).max(1);
                inner.events.push((cookie, sink.clone()));
                drop(inner);
                Ok(cookie)
            }

            fn Unadvise(&self, dwcookie: u32) -> Result<()> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.Unadvise(dwcookie) };
                }
                lock_inner(&self.inner)
                    .events
                    .retain(|(c, _)| *c != dwcookie);
                Ok(())
            }

            fn SetOptions(&self, fos: FILEOPENDIALOGOPTIONS) -> Result<()> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.SetOptions(fos) };
                }
                lock_inner(&self.inner).recorded.options = fos.0;
                Ok(())
            }

            fn GetOptions(&self) -> Result<FILEOPENDIALOGOPTIONS> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.GetOptions() };
                }
                Ok(FILEOPENDIALOGOPTIONS(
                    lock_inner(&self.inner).recorded.options,
                ))
            }

            fn SetDefaultFolder(&self, psi: Ref<'_, IShellItem>) -> Result<()> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.SetDefaultFolder(psi.as_ref()) };
                }
                let path = psi.as_ref().and_then(item_fs_path);
                let mut inner = lock_inner(&self.inner);
                inner.raw_default_folder = psi.as_ref().cloned();
                inner.recorded.default_dir = path;
                drop(inner);
                Ok(())
            }

            fn SetFolder(&self, psi: Ref<'_, IShellItem>) -> Result<()> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.SetFolder(psi.as_ref()) };
                }
                let path = psi.as_ref().and_then(item_fs_path);
                let mut inner = lock_inner(&self.inner);
                inner.raw_folder = psi.as_ref().cloned();
                if psi.is_some() {
                    if let Some(path) = path {
                        inner.recorded.start_dir = Some(path);
                    } else {
                        inner.recorded.fallback_reason = Some("non-filesystem-folder".to_owned());
                    }
                } else {
                    inner.recorded.start_dir = None;
                }
                drop(inner);
                Ok(())
            }

            fn GetFolder(&self) -> Result<IShellItem> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.GetFolder() };
                }
                let inner = lock_inner(&self.inner);
                inner
                    .final_folder
                    .clone()
                    .or_else(|| inner.raw_folder.clone())
                    .or_else(|| inner.raw_default_folder.clone())
                    .ok_or_else(|| E_FAIL.into())
            }

            fn GetCurrentSelection(&self) -> Result<IShellItem> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.GetCurrentSelection() };
                }
                lock_inner(&self.inner)
                    .result_items
                    .first()
                    .cloned()
                    .ok_or_else(|| E_FAIL.into())
            }

            fn SetFileName(&self, pszname: &PCWSTR) -> Result<()> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.SetFileName(*pszname) };
                }
                // SAFETY: Caller passes valid NUL-terminated UTF-16 string or null.
                let name = unsafe { pcwstr_to_string(*pszname) };
                lock_inner(&self.inner).recorded.file_name = name;
                Ok(())
            }

            fn GetFileName(&self) -> Result<PWSTR> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.GetFileName() };
                }
                let text = {
                    let inner = lock_inner(&self.inner);
                    inner
                        .final_file_name
                        .as_deref()
                        .or(inner.recorded.file_name.as_deref())
                        .unwrap_or("")
                        .to_owned()
                };
                alloc_co_task_pwstr(&text)
            }

            fn SetTitle(&self, psztitle: &PCWSTR) -> Result<()> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.SetTitle(*psztitle) };
                }
                // SAFETY: Caller passes valid NUL-terminated UTF-16 string or null.
                let title = unsafe { pcwstr_to_string(*psztitle) };
                lock_inner(&self.inner).recorded.title = title;
                Ok(())
            }

            fn SetOkButtonLabel(&self, psztext: &PCWSTR) -> Result<()> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.SetOkButtonLabel(*psztext) };
                }
                // SAFETY: Caller passes valid NUL-terminated UTF-16 string or null.
                let label = unsafe { pcwstr_to_string(*psztext) };
                lock_inner(&self.inner).recorded.ok_label = label;
                Ok(())
            }

            fn SetFileNameLabel(&self, pszlabel: &PCWSTR) -> Result<()> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.SetFileNameLabel(*pszlabel) };
                }
                // SAFETY: Caller passes valid NUL-terminated UTF-16 string or null.
                let label = unsafe { pcwstr_to_string(*pszlabel) };
                lock_inner(&self.inner).recorded.file_name_label = label;
                Ok(())
            }

            fn GetResult(&self) -> Result<IShellItem> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.GetResult() };
                }
                lock_inner(&self.inner)
                    .result_items
                    .first()
                    .cloned()
                    .ok_or_else(|| E_FAIL.into())
            }

            fn AddPlace(&self, psi: Ref<'_, IShellItem>, fdap: FDAP) -> Result<()> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.AddPlace(psi.as_ref(), fdap) };
                }
                if let Some(item) = psi.as_ref() {
                    let path = item_fs_path(item);
                    let mut inner = lock_inner(&self.inner);
                    inner.raw_places.push((item.clone(), fdap));
                    if let Some(path) = path {
                        inner.recorded.custom_places.push(path);
                    }
                }
                Ok(())
            }

            fn SetDefaultExtension(&self, pszdefaultextension: &PCWSTR) -> Result<()> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.SetDefaultExtension(*pszdefaultextension) };
                }
                // SAFETY: Caller passes valid NUL-terminated UTF-16 string or null.
                let ext = unsafe { pcwstr_to_string(*pszdefaultextension) };
                lock_inner(&self.inner).recorded.default_extension = ext;
                Ok(())
            }

            fn Close(&self, hr: windows::core::HRESULT) -> Result<()> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.Close(hr) };
                }
                Ok(())
            }

            fn SetClientGuid(&self, guid: *const GUID) -> Result<()> {
                if guid.is_null() {
                    return Err(E_INVALIDARG.into());
                }
                // SAFETY: Checked non-null pointer to caller's `GUID`.
                let g = unsafe { *guid };
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.SetClientGuid(&raw const g) };
                }
                let mut inner = lock_inner(&self.inner);
                inner.raw_client_guid = Some(g);
                inner.recorded.client_guid = Some(format!("{g:?}"));
                Ok(())
            }

            fn ClearClientData(&self) -> Result<()> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    // SAFETY: Forwarding to valid native `IFileDialog`.
                    return unsafe { native.ClearClientData() };
                }
                let mut inner = lock_inner(&self.inner);
                inner.raw_client_guid = None;
                inner.recorded.client_guid = None;
                drop(inner);
                Ok(())
            }

            fn SetFilter(&self, pfilter: Ref<'_, IShellItemFilter>) -> Result<()> {
                let native = lock_inner(&self.inner).ensure_native("custom-shell-item-filter")?;
                // SAFETY: Forwarding deprecated `SetFilter` to native dialog.
                unsafe { native.SetFilter(pfilter.as_ref()) }
            }
        }

        impl IFileDialog2_Impl for $impl_name {
            fn SetCancelButtonLabel(&self, pszlabel: &PCWSTR) -> Result<()> {
                if let Some(native) = native_if_delegated(&self.inner) {
                    let dlg2 = native.cast::<IFileDialog2>()?;
                    // SAFETY: Forwarding to valid native `IFileDialog2`.
                    return unsafe { dlg2.SetCancelButtonLabel(*pszlabel) };
                }
                // SAFETY: Caller passes valid NUL-terminated UTF-16 string or null.
                let label = unsafe { pcwstr_to_string(*pszlabel) };
                lock_inner(&self.inner).recorded.cancel_label = label;
                Ok(())
            }

            fn SetNavigationRoot(&self, psi: Ref<'_, IShellItem>) -> Result<()> {
                let native = lock_inner(&self.inner).ensure_native("custom-navigation-root")?;
                let dlg2 = native.cast::<IFileDialog2>()?;
                // SAFETY: Forwarding to valid native `IFileDialog2`.
                unsafe { dlg2.SetNavigationRoot(psi.as_ref()) }
            }
        }

        impl IFileDialogCustomize_Impl for $impl_name {
            fn EnableOpenDropDown(&self, dwidc: u32) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-open-dropdown")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.EnableOpenDropDown(dwidc) }
            }

            fn AddMenu(&self, dwidc: u32, pszlabel: &PCWSTR) -> Result<()> {
                let cust = lock_inner(&self.inner).ensure_native_customize("customize-add-menu")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.AddMenu(dwidc, *pszlabel) }
            }

            fn AddPushButton(&self, dwidc: u32, pszlabel: &PCWSTR) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-add-button")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.AddPushButton(dwidc, *pszlabel) }
            }

            fn AddComboBox(&self, dwidc: u32) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-add-combobox")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.AddComboBox(dwidc) }
            }

            fn AddRadioButtonList(&self, dwidc: u32) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-add-radiolist")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.AddRadioButtonList(dwidc) }
            }

            fn AddCheckButton(&self, dwidc: u32, pszlabel: &PCWSTR, bchecked: BOOL) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-add-check")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.AddCheckButton(dwidc, *pszlabel, bchecked.as_bool()) }
            }

            fn AddEditBox(&self, dwidc: u32, psztext: &PCWSTR) -> Result<()> {
                let cust = lock_inner(&self.inner).ensure_native_customize("customize-add-edit")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.AddEditBox(dwidc, *psztext) }
            }

            fn AddSeparator(&self, dwidc: u32) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-add-separator")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.AddSeparator(dwidc) }
            }

            fn AddText(&self, dwidc: u32, psztext: &PCWSTR) -> Result<()> {
                let cust = lock_inner(&self.inner).ensure_native_customize("customize-add-text")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.AddText(dwidc, *psztext) }
            }

            fn SetControlLabel(&self, dwidc: u32, pszlabel: &PCWSTR) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-set-label")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.SetControlLabel(dwidc, *pszlabel) }
            }

            fn GetControlState(&self, dwidc: u32) -> Result<CDCONTROLSTATEF> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-get-state")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.GetControlState(dwidc) }
            }

            fn SetControlState(&self, dwidc: u32, dwstate: CDCONTROLSTATEF) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-set-state")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.SetControlState(dwidc, dwstate) }
            }

            fn GetEditBoxText(&self, dwidc: u32) -> Result<*mut u16> {
                let cust = lock_inner(&self.inner).ensure_native_customize("customize-get-edit")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.GetEditBoxText(dwidc) }
            }

            fn SetEditBoxText(&self, dwidc: u32, psztext: &PCWSTR) -> Result<()> {
                let cust = lock_inner(&self.inner).ensure_native_customize("customize-set-edit")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.SetEditBoxText(dwidc, *psztext) }
            }

            fn GetCheckButtonState(&self, dwidc: u32) -> Result<BOOL> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-get-check")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.GetCheckButtonState(dwidc) }
            }

            fn SetCheckButtonState(&self, dwidc: u32, bchecked: BOOL) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-set-check")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.SetCheckButtonState(dwidc, bchecked.as_bool()) }
            }

            fn AddControlItem(&self, dwidc: u32, dwiditem: u32, pszlabel: &PCWSTR) -> Result<()> {
                let cust = lock_inner(&self.inner).ensure_native_customize("customize-add-item")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.AddControlItem(dwidc, dwiditem, *pszlabel) }
            }

            fn RemoveControlItem(&self, dwidc: u32, dwiditem: u32) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-remove-item")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.RemoveControlItem(dwidc, dwiditem) }
            }

            fn RemoveAllControlItems(&self, dwidc: u32) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-remove-all")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.RemoveAllControlItems(dwidc) }
            }

            fn GetControlItemState(&self, dwidc: u32, dwiditem: u32) -> Result<CDCONTROLSTATEF> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-get-item-state")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.GetControlItemState(dwidc, dwiditem) }
            }

            fn SetControlItemState(
                &self,
                dwidc: u32,
                dwiditem: u32,
                dwstate: CDCONTROLSTATEF,
            ) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-set-item-state")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.SetControlItemState(dwidc, dwiditem, dwstate) }
            }

            fn GetSelectedControlItem(&self, dwidc: u32) -> Result<u32> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-get-selected")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.GetSelectedControlItem(dwidc) }
            }

            fn SetSelectedControlItem(&self, dwidc: u32, dwiditem: u32) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-set-selected")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.SetSelectedControlItem(dwidc, dwiditem) }
            }

            fn StartVisualGroup(&self, dwidc: u32, pszlabel: &PCWSTR) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-start-group")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.StartVisualGroup(dwidc, *pszlabel) }
            }

            fn EndVisualGroup(&self) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-end-group")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.EndVisualGroup() }
            }

            fn MakeProminent(&self, dwidc: u32) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-prominent")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.MakeProminent(dwidc) }
            }

            fn SetControlItemText(
                &self,
                dwidc: u32,
                dwiditem: u32,
                pszlabel: &PCWSTR,
            ) -> Result<()> {
                let cust =
                    lock_inner(&self.inner).ensure_native_customize("customize-set-item-text")?;
                // SAFETY: Delegating directly to native `IFileDialogCustomize`.
                unsafe { cust.SetControlItemText(dwidc, dwiditem, *pszlabel) }
            }
        }
    };
}

/// COM object implementing `CLSID_FileOpenDialog`.
#[implement(IFileOpenDialog, IFileDialog2, IFileDialogCustomize)]
pub struct ArkeOpenDialog {
    inner: Mutex<Inner>,
}

impl ArkeOpenDialog {
    /// Creates a new `IFileOpenDialog` shim instance.
    pub fn new() -> Self {
        note_object_created();
        Self {
            inner: Mutex::new(Inner::new(DialogKind::Open)),
        }
    }
}

impl_common_dialog!(ArkeOpenDialog, ArkeOpenDialog_Impl);

impl IFileOpenDialog_Impl for ArkeOpenDialog_Impl {
    fn GetResults(&self) -> Result<IShellItemArray> {
        if let Some(native) = native_if_delegated(&self.inner) {
            let open = native.cast::<IFileOpenDialog>()?;
            // SAFETY: Forwarding to valid native `IFileOpenDialog`.
            return unsafe { open.GetResults() };
        }
        let items = lock_inner(&self.inner).result_items.clone();
        shell_item_array_from_items(&items)
    }

    fn GetSelectedItems(&self) -> Result<IShellItemArray> {
        if let Some(native) = native_if_delegated(&self.inner) {
            let open = native.cast::<IFileOpenDialog>()?;
            // SAFETY: Forwarding to valid native `IFileOpenDialog`.
            return unsafe { open.GetSelectedItems() };
        }
        let items = lock_inner(&self.inner).result_items.clone();
        shell_item_array_from_items(&items)
    }
}

/// COM object implementing `CLSID_FileSaveDialog`.
#[implement(IFileSaveDialog, IFileDialog2, IFileDialogCustomize)]
pub struct ArkeSaveDialog {
    inner: Mutex<Inner>,
}

impl ArkeSaveDialog {
    /// Creates a new `IFileSaveDialog` shim instance.
    pub fn new() -> Self {
        note_object_created();
        Self {
            inner: Mutex::new(Inner::new(DialogKind::Save)),
        }
    }
}

impl_common_dialog!(ArkeSaveDialog, ArkeSaveDialog_Impl);

impl IFileSaveDialog_Impl for ArkeSaveDialog_Impl {
    fn SetSaveAsItem(&self, psi: Ref<'_, IShellItem>) -> Result<()> {
        if let Some(native) = native_if_delegated(&self.inner) {
            let save = native.cast::<IFileSaveDialog>()?;
            // SAFETY: Forwarding to valid native `IFileSaveDialog`.
            return unsafe { save.SetSaveAsItem(psi.as_ref()) };
        }
        let path = psi.as_ref().and_then(item_fs_path);
        let mut inner = lock_inner(&self.inner);
        inner.raw_save_as_item = psi.as_ref().cloned();
        if let Some(path) = path {
            if let Some(parent) = path.parent() {
                inner.recorded.start_dir = Some(PathBuf::from(parent));
            }
            if let Some(name) = path.file_name() {
                inner.recorded.file_name = Some(name.to_string_lossy().into_owned());
            }
        }
        drop(inner);
        Ok(())
    }

    fn SetProperties(&self, pstore: Ref<'_, IPropertyStore>) -> Result<()> {
        let native = lock_inner(&self.inner).ensure_native("save-set-properties")?;
        let save = native.cast::<IFileSaveDialog>()?;
        // SAFETY: Forwarding to valid native `IFileSaveDialog`.
        unsafe { save.SetProperties(pstore.as_ref()) }
    }

    fn SetCollectedProperties(
        &self,
        plist: Ref<'_, IPropertyDescriptionList>,
        fappenddefault: BOOL,
    ) -> Result<()> {
        let native = lock_inner(&self.inner).ensure_native("save-collected-properties")?;
        let save = native.cast::<IFileSaveDialog>()?;
        // SAFETY: Forwarding to valid native `IFileSaveDialog`.
        unsafe { save.SetCollectedProperties(plist.as_ref(), fappenddefault.as_bool()) }
    }

    fn GetProperties(&self) -> Result<IPropertyStore> {
        if let Some(native) = native_if_delegated(&self.inner) {
            let save = native.cast::<IFileSaveDialog>()?;
            // SAFETY: Forwarding to valid native `IFileSaveDialog`.
            return unsafe { save.GetProperties() };
        }
        Err(E_NOTIMPL.into())
    }

    fn ApplyProperties(
        &self,
        psi: Ref<'_, IShellItem>,
        pstore: Ref<'_, IPropertyStore>,
        hwnd: HWND,
        psink: Ref<'_, IFileOperationProgressSink>,
    ) -> Result<()> {
        if let Some(native) = native_if_delegated(&self.inner) {
            let save = native.cast::<IFileSaveDialog>()?;
            // SAFETY: Forwarding to valid native `IFileSaveDialog`.
            return unsafe {
                save.ApplyProperties(psi.as_ref(), pstore.as_ref(), hwnd, psink.as_ref())
            };
        }
        Ok(())
    }
}
