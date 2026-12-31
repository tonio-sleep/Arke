// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Modal IPC bridge from `arke_dialog_shim.dll` to Arke Picker.
//!
//! Fast path: connects **directly** to an already-running resident Arke's Windows named pipe
//! (`\\.\pipe\arke[...].<session>.<user>`) with zero child-process spawn, grants foreground rights
//! to the resident PID, and sends an integration API `"cmd": "pick"` request. That cuts dialog
//! open latency from ~500–1500 ms down to ~20–40 ms.
//!
//! Fallback path: if no resident Arke is running yet, spawns `arke.exe --picker-host`, sends one
//! JSON [`PickerRequest`] line over stdin, and reads one JSON [`PickerReply`] line from stdout.
//!
//! While waiting, the calling STA thread pumps Win32 messages via `MsgWaitForMultipleObjects` and
//! disables/re-enables `hwnd_owner` through an RAII drop guard, keeping the host app responsive
//! and guaranteeing the owner window is never left disabled.

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::windows::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;

use arke_picker_proto::{KILL_SWITCH_ENV, PICKER_HOST_ARG, PickerReply, PickerRequest};
use windows::Win32::Foundation::{
    ERROR_MORE_DATA, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, HWND,
    WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_MODE, OPEN_EXISTING, ReadFile, WriteFile,
};
use windows::Win32::System::Pipes::{
    GetNamedPipeServerProcessId, PIPE_READMODE_MESSAGE, SetNamedPipeHandleState, WaitNamedPipeW,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{CreateEventW, GetCurrentProcessId, SetEvent};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetActiveWindow, IsWindowEnabled};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, DispatchMessageW, GetForegroundWindow,
    GetWindowThreadProcessId, IsWindow, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW,
    QS_ALLINPUT, SetForegroundWindow, TranslateMessage,
};
use windows::core::{Owned, PCWSTR};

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

/// Resolves an effective owner HWND: prefers `explicit`, otherwise falls back to the current
/// process's active or foreground window so apps calling `Show(None)` still keep the picker on top.
fn resolve_owner(explicit: HWND) -> HWND {
    // SAFETY: `IsWindow` safely validates any HWND (including null).
    if !explicit.0.is_null() && unsafe { IsWindow(Some(explicit)) }.as_bool() {
        return explicit;
    }
    // SAFETY: Plain Win32 query for current process ID.
    let self_pid = unsafe { GetCurrentProcessId() };
    // SAFETY: Plain Win32 queries for active / foreground window.
    let candidates = [unsafe { GetActiveWindow() }, unsafe {
        GetForegroundWindow()
    }];
    for hwnd in candidates {
        if hwnd.0.is_null() {
            continue;
        }
        let mut pid = 0u32;
        // SAFETY: `pid` is a valid out pointer.
        let _ = unsafe { GetWindowThreadProcessId(hwnd, Some(&raw mut pid)) };
        if pid == self_pid {
            return hwnd;
        }
    }
    HWND::default()
}

/// Sends `request` to Arke Picker (direct resident pipe first, then `--picker-host` fallback)
/// and waits modally while pumping owner messages.
pub(crate) fn run_picker(
    arke_exe: &Path,
    request: &PickerRequest,
    owner: HWND,
) -> Result<PickerReply, String> {
    let effective_owner = resolve_owner(owner);
    let mut request = request.clone();
    if request.owner_hwnd.is_none() && !effective_owner.0.is_null() {
        request.owner_hwnd = Some(effective_owner.0 as isize);
    }

    // Grant foreground activation rights while the calling application is still the active
    // foreground process so Arke's picker window always rises immediately on top.
    // SAFETY: Plain Win32 call with no pointer arguments.
    let _ = unsafe { AllowSetForegroundWindow(ASFW_ANY) };

    // Create a manual-reset event signaled when the worker thread finishes reading the reply.
    // SAFETY: Standard Win32 event creation; owned and closed on drop.
    let raw_event = unsafe { CreateEventW(None, true, false, None) }
        .map_err(|e| format!("CreateEventW failed: {e}"))?;
    // SAFETY: `raw_event` is a freshly created handle owned exclusively here.
    let event = unsafe { Owned::new(raw_event) };
    let event_raw = (*event).0 as isize;
    let exe_owned = arke_exe.to_path_buf();

    let (tx, rx) = mpsc::channel::<Result<PickerReply, String>>();
    let worker = std::thread::Builder::new()
        .name("arke-shim-ipc".into())
        .spawn(move || {
            let outcome = run_via_resident_pipe(&exe_owned, &request)
                .unwrap_or_else(|| run_via_picker_host(&exe_owned, &request));
            let _ = tx.send(outcome);
            let h = HANDLE(event_raw as *mut core::ffi::c_void);
            // SAFETY: `event` stays alive on the caller stack until `worker.join()` completes.
            let _ = unsafe { SetEvent(h) };
        })
        .map_err(|e| format!("spawn ipc thread: {e}"))?;

    let _owner_guard = OwnerGuard::enter(effective_owner);
    let wait_handles = [*event];
    loop {
        // SAFETY: `wait_handles` contains a single valid event handle; 30 ms timeout keeps the
        // loop snappy even if a message arrived before entering `MsgWaitForMultipleObjects`.
        let wait =
            unsafe { MsgWaitForMultipleObjects(Some(&wait_handles), false, 30, QS_ALLINPUT) };
        if wait == WAIT_OBJECT_0 {
            break;
        }
        let mut msg = MSG::default();
        // SAFETY: Standard Win32 STA message pump so the host app repaints cleanly while modal.
        while unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
            if msg.message == windows::Win32::UI::WindowsAndMessaging::WM_QUIT {
                // SAFETY: Re-post WM_QUIT for the caller's outer loop after modal completion.
                unsafe {
                    windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(msg.wParam.0 as i32);
                }
                break;
            }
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

/// Fast path: sends `{"v":1,"cmd":"pick","request":...}` directly to a running resident Arke's
/// named pipe, avoiding spawning a child process. Returns `None` when no resident pipe is open.
fn run_via_resident_pipe(
    arke_exe: &Path,
    request: &PickerRequest,
) -> Option<Result<PickerReply, String>> {
    let pipe = connect_resident_pipe(arke_exe)?;
    let mut server_pid = 0u32;
    // SAFETY: `pipe` is a valid pipe handle; `server_pid` is a valid out pointer.
    if unsafe { GetNamedPipeServerProcessId(*pipe, &raw mut server_pid) }.is_ok() {
        // SAFETY: Plain Win32 call granting foreground permission to the resident Arke PID.
        let _ = unsafe { AllowSetForegroundWindow(server_pid) };
    }

    let envelope = serde_json::json!({
        "v": 1,
        "cmd": "pick",
        "request": request,
    });
    let json = match serde_json::to_string(&envelope) {
        Ok(s) => s,
        Err(e) => return Some(Err(format!("encode pipe request: {e}"))),
    };
    let wire = encode_api_wire(&json);
    let mut written = 0u32;
    // SAFETY: `pipe` is an open duplex pipe handle and `wire` is valid for the call.
    if unsafe { WriteFile(*pipe, Some(&wire), Some(&raw mut written), None) }.is_err() {
        return None;
    }
    let reply_bytes = read_pipe_message(*pipe)?;
    let parsed: serde_json::Value = match serde_json::from_slice(&reply_bytes) {
        Ok(v) => v,
        Err(e) => return Some(Err(format!("invalid pipe reply JSON: {e}"))),
    };
    if let Some(result) = parsed.get("result") {
        match serde_json::from_value::<PickerReply>(result.clone()) {
            Ok(reply) => return Some(Ok(reply)),
            Err(e) => return Some(Err(format!("invalid pipe PickerReply: {e}"))),
        }
    }
    // Older resident Arke that does not know `cmd: "pick"` -> fall back cleanly to `--picker-host`.
    None
}

/// Fallback path: spawns `arke.exe --picker-host` when no resident Arke is running.
fn run_via_picker_host(arke_exe: &Path, request: &PickerRequest) -> Result<PickerReply, String> {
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

    // SAFETY: Plain Win32 call allowing the Arke Picker process to take foreground.
    let _ = unsafe { AllowSetForegroundWindow(child.id()) };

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
}

/// Encodes `Request::Api(json)` in Arke's resident pipe wire format (NUL-terminated UTF-16LE fields).
fn encode_api_wire(json: &str) -> Vec<u8> {
    let mut units: Vec<u16> = Vec::with_capacity(json.len() + 6);
    units.extend("api".encode_utf16());
    units.push(0);
    units.extend(json.encode_utf16());
    units.push(0);
    let mut out = Vec::with_capacity(units.len() * 2);
    for u in units {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

/// Candidate named-pipe names for a resident Arke in the current Windows session & user.
fn candidate_pipe_names(arke_exe: &Path) -> Vec<Vec<u16>> {
    let mut session = 0u32;
    // SAFETY: Plain Win32 query for current process ID.
    let pid = unsafe { GetCurrentProcessId() };
    // SAFETY: Valid out pointer.
    let _ = unsafe { ProcessIdToSessionId(pid, &raw mut session) };
    let user = std::env::var("USERNAME").unwrap_or_default();

    let portable = portable_suffix(arke_exe);
    let profiles: &[&str] = if cfg!(debug_assertions) {
        &["-dbg", ""]
    } else {
        &["", "-dbg"]
    };
    let mut names = Vec::with_capacity(profiles.len());
    for profile in profiles {
        let s = format!(r"\\.\pipe\arke{profile}{portable}.{session}.{user}");
        let mut wide: Vec<u16> = s.encode_utf16().collect();
        wide.push(0);
        names.push(wide);
    }
    names
}

/// Matches Arke's portable-mode pipe suffix when `data` or `portable` sits beside `arke.exe`.
fn portable_suffix(arke_exe: &Path) -> String {
    let Some(dir) = arke_exe.parent() else {
        return String::new();
    };
    if dir.join("data").is_dir() || dir.join("portable").is_file() {
        let key = dir.to_string_lossy().to_lowercase();
        let hash = fnv1a_64(key.as_bytes());
        format!("-p{hash:016x}")
    } else {
        String::new()
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn connect_resident_pipe(arke_exe: &Path) -> Option<Owned<HANDLE>> {
    for name in candidate_pipe_names(arke_exe) {
        if let Some(handle) = try_open_pipe(&name) {
            return Some(handle);
        }
    }
    None
}

fn try_open_pipe(name: &[u16]) -> Option<Owned<HANDLE>> {
    for attempt in 0..2 {
        // SAFETY: `name` is NUL-terminated UTF-16 valid for the duration of the call.
        let opened = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                GENERIC_READ.0 | GENERIC_WRITE.0,
                FILE_SHARE_MODE(0),
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        };
        if let Ok(handle) = opened {
            // SAFETY: `handle` is freshly opened and owned exclusively here.
            let owned = unsafe { Owned::new(handle) };
            let mode = PIPE_READMODE_MESSAGE;
            // SAFETY: `owned` is a valid pipe handle and `mode` is valid for the call.
            let _ = unsafe { SetNamedPipeHandleState(*owned, Some(&raw const mode), None, None) };
            return Some(owned);
        }
        // SAFETY: Reads this thread's last Win32 error set by `CreateFileW`.
        let err = unsafe { GetLastError() };
        if err == ERROR_PIPE_BUSY && attempt == 0 {
            // SAFETY: `name` is NUL-terminated UTF-16 valid for the call.
            if unsafe { WaitNamedPipeW(PCWSTR(name.as_ptr()), 250) }.as_bool() {
                continue;
            }
        }
        return None;
    }
    None
}

fn read_pipe_message(pipe: HANDLE) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let mut read = 0u32;
        // SAFETY: `pipe` is valid, `chunk` is writable, and `read` is a valid out pointer.
        let ok = unsafe { ReadFile(pipe, Some(&mut chunk), Some(&raw mut read), None) };
        out.extend_from_slice(&chunk[..read as usize]);
        match ok {
            Ok(()) => return Some(out),
            Err(err) if err.code() == ERROR_MORE_DATA.to_hresult() => {}
            Err(_) => return None,
        }
    }
}
