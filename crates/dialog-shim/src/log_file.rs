// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Lightweight rotating diagnostic log for `arke_dialog_shim.dll` at
//! `%LOCALAPPDATA%\Arke\dialog-shim.log`. Never panics or blocks host apps on I/O failure.

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use arke_picker_proto::SHIM_LOG_FILE;

/// Maximum log size before rotating to `dialog-shim.log.1` (2 MiB).
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

/// Returns `%LOCALAPPDATA%\Arke`.
pub(crate) fn data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join("Arke"))
}

/// Appends one diagnostic line to `%LOCALAPPDATA%\Arke\dialog-shim.log`.
pub(crate) fn write_line(process: &str, message: &str) {
    let Some(dir) = data_dir() else {
        return;
    };
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(SHIM_LOG_FILE);
    if fs::metadata(&path).is_ok_and(|meta| meta.len() >= MAX_LOG_BYTES) {
        let rotated = dir.join(format!("{SHIM_LOG_FILE}.1"));
        let _ = fs::remove_file(&rotated);
        let _ = fs::rename(&path, &rotated);
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let pid = std::process::id();
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(file, "[{ts}] pid={pid} proc={process} {message}");
    }
}
