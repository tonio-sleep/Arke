// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Modal IPC bridge from `arke_dialog_shim.dll` to `arke.exe --picker-host`.
//!
//! Spawns `arke.exe --picker-host` (which itself fast-paths into the resident Arke pipe when one
//! is running, or hosts a standalone GPUI picker window otherwise), sends one JSON
//! [`PickerRequest`] line over stdin, and reads one JSON [`PickerReply`] line from stdout.
//!
//! While waiting for the picker window, the calling STA thread pumps Win32 messages via
//! `MsgWaitForMultipleObjects` and disables/re-enables `hwnd_owner` through an RAII drop guard,
//! keeping the host app responsive and guaranteeing the owner window is never left disabled.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::windows::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;

use arke_picker_proto::{KILL_SWITCH_ENV, PICKER_HOST_ARG, PickerReply, PickerRequest};
use windows::Win32::Foundation::{HANDLE, HWND, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{CreateEventW, SetEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, DispatchMessageW, IsWindow, MSG, MsgWaitForMultipleObjects,
    PM_REMOVE, PeekMessageW, QS_ALLINPUT, SetForegroundWindow, TranslateMessage,
};
use windows::core::Owned;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// RAII modal owner guard: disables `owner` while the picker is open and unconditionally
/// re-enables and restores focus to `owner` on drop (even on panic or early return).
struct OwnerGuard {
    owner: Option<HWND>,
    was_enabled: bool,
}

impl OwnerGuard {
    fn enter(owner: HWND) -> Self {
        if owner.0.is_null() {
            return Self {
                owner: None,
                was_enabled: false,
            };
        }
        // SAFETY: `owner` is a caller-supplied HWND checked non-null; `IsWindow` validates it.
        if !unsafe { IsWindow(Some(owner)) }.as_bool() {
            return Self {
                owner: None,
                was_enabled: false,
            };
        }
        // SAFETY: Validated HWND above.
        let was_enabled = unsafe { IsWindowEnabled(owner) }.as_bool();
        if was_enabled {
            // SAFETY: Validated HWND; re-enabled unconditionally in `Drop`.
            let _ = unsafe { EnableWindow(owner, false) };
        }
        Self {
            owner: Some(owner),
            was_enabled,
        }
    }
}

impl Drop for OwnerGuard {
    fn drop(&mut self) {
        if let Some(owner) = self.owner
            && self.was_enabled
        {
            // SAFETY: Restores the owner window's enabled state after modal picker completion.
            let _ = unsafe { EnableWindow(owner, true) };
            // SAFETY: Returns foreground focus cleanly back to the calling application.
            let _ = unsafe { SetForegroundWindow(owner) };
        }
    }
}

/// Sends `request` to `arke_exe --picker-host` and waits modally while pumping owner messages.
pub(crate) fn run_picker(
    arke_exe: &Path,
    request: &PickerRequest,
    owner: HWND,
) -> Result<PickerReply, String> {
    let encoded = serde_json::to_string(request).map_err(|e| format!("encode request: {e}"))?;
    let mut child = Command::new(arke_exe)
        .arg(PICKER_HOST_ARG)
        // Prevent any nested native dialog inside Arke from re-entering this COM shim.
        .env(KILL_SWITCH_ENV, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("spawn arke.exe failed: {e}"))?;

    // SAFETY: Plain Win32 call allowing the Arke Picker window to take the foreground.
    let _ = unsafe { AllowSetForegroundWindow(child.id()) };

    // Create a manual-reset event signaled when the worker thread finishes reading the reply.
    // SAFETY: Standard Win32 event creation; owned and closed on drop.
    let raw_event = unsafe { CreateEventW(None, true, false, None) }
        .map_err(|e| format!("CreateEventW failed: {e}"))?;
    // SAFETY: `raw_event` is a freshly created handle owned exclusively here.
    let event = unsafe { Owned::new(raw_event) };
    let event_raw = (*event).0 as isize;

    let (tx, rx) = mpsc::channel::<Result<PickerReply, String>>();
    let worker = std::thread::Builder::new()
        .name("arke-shim-ipc".into())
        .spawn(move || {
            let outcome = (|| -> Result<PickerReply, String> {
                if let Some(mut stdin) = child.stdin.take() {
                    writeln!(stdin, "{encoded}").map_err(|e| format!("write stdin: {e}"))?;
                    let _ = stdin.flush();
                }
                let mut line = String::new();
                if let Some(stdout) = child.stdout.take() {
                    BufReader::new(stdout)
                        .read_line(&mut line)
                        .map_err(|e| format!("read stdout: {e}"))?;
                }
                let _ = child.wait();
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    return Err("picker-host exited without a reply".to_owned());
                }
                serde_json::from_str::<PickerReply>(trimmed)
                    .map_err(|e| format!("invalid picker reply JSON: {e}"))
            })();
            let _ = tx.send(outcome);
            let h = HANDLE(event_raw as *mut core::ffi::c_void);
            // SAFETY: `event` stays alive on the caller stack until `worker.join()` completes.
            let _ = unsafe { SetEvent(h) };
        })
        .map_err(|e| format!("spawn ipc thread: {e}"))?;

    let _owner_guard = OwnerGuard::enter(owner);
    let wait_handles = [*event];
    loop {
        // SAFETY: `wait_handles` contains a single valid event handle; 50 ms timeout keeps the
        // loop responsive even if a message arrived before entering `MsgWaitForMultipleObjects`.
        let wait =
            unsafe { MsgWaitForMultipleObjects(Some(&wait_handles), false, 50, QS_ALLINPUT) };
        if wait == WAIT_OBJECT_0 {
            break;
        }
        let mut msg = MSG::default();
        // SAFETY: Standard Win32 STA message pump so the host app repaints cleanly while modal.
        while unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            // SAFETY: Standard message translation for the dequeued message.
            let _ = unsafe { TranslateMessage(&raw const msg) };
            // SAFETY: Standard message dispatch for the dequeued message.
            let _ = unsafe { DispatchMessageW(&raw const msg) };
        }
    }
    let _ = worker.join();
    rx.recv()
        .unwrap_or_else(|_| Err("ipc worker disconnected".to_owned()))
}
