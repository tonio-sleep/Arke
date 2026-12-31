// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! CLI entry points for Arke Picker (`--pick-file`, `--pick-folder`, `--picker-host`) and the
//! reversible Windows Common Item Dialog HKCU shim (`--dialog-enable`, `--dialog-disable`,
//! `--dialog-status`).

use std::ffi::OsString;
use std::io::BufRead as _;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use arke_core::dialog_shim::{
    PICKER_HOST_ARG, PickerFilter, PickerMode, PickerReply, PickerRequest,
};

use crate::bench_index::console;
use crate::{api, instance, platform};

/// CLI flag: open Arke Picker in file-picking (or `--save`) mode.
pub(crate) const PICK_FILE_ARG: &str = "--pick-file";
/// CLI flag: open Arke Picker in folder-picking mode.
pub(crate) const PICK_FOLDER_ARG: &str = "--pick-folder";
/// CLI flag: register the per-user HKCU Common Item Dialog shim.
pub(crate) const DIALOG_ENABLE_ARG: &str = "--dialog-enable";
/// CLI flag: unregister the per-user HKCU Common Item Dialog shim (instant restore).
pub(crate) const DIALOG_DISABLE_ARG: &str = "--dialog-disable";
/// CLI flag: report the current status of the HKCU Common Item Dialog shim.
pub(crate) const DIALOG_STATUS_ARG: &str = "--dialog-status";
/// CLI flag: apply the Smooth live-blur glass appearance preset to settings.json.
pub(crate) const APPLY_SMOOTH_ARG: &str = "--apply-smooth";

/// How long CLI / shim waits for an interactive pick over the resident Arke pipe.
const INTERACTIVE_PIPE_TIMEOUT: Duration = Duration::from_secs(3600);

/// Parsed one-shot picker or dialog-shim CLI command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CliAction {
    /// Interactive file/folder/save picker (`--pick-file` or `--pick-folder`).
    Pick(PickerRequest),
    /// Internal stdio JSON picker host (`--picker-host`, used by `arke_dialog_shim.dll`).
    Host,
    /// Enable the HKCU Common Item Dialog COM shim (`--dialog-enable [--dll <path>]`).
    DialogEnable { dll: Option<PathBuf> },
    /// Disable the HKCU Common Item Dialog COM shim (`--dialog-disable`).
    DialogDisable,
    /// Print status of the HKCU Common Item Dialog COM shim (`--dialog-status [--json]`).
    DialogStatus { json: bool },
    /// Apply the Smooth live-blur glass appearance preset to `settings.json` (`--apply-smooth`).
    ApplySmooth,
}

/// Checks whether raw OS arguments invoke a picker or dialog-shim CLI command.
/// Returns `Ok(None)` for normal Arke launches, `Ok(Some(action))` for a valid picker/shim
/// command, or `Err(message)` for malformed picker CLI arguments.
pub(crate) fn parse_cli(args: &[OsString]) -> Result<Option<CliAction>, String> {
    let Some(first) = args.get(1).and_then(|s| s.to_str()) else {
        return Ok(None);
    };
    match first {
        PICK_FILE_ARG => parse_pick_args(PickerMode::OpenFile, &args[2..]).map(Some),
        PICK_FOLDER_ARG => parse_pick_args(PickerMode::OpenFolder, &args[2..]).map(Some),
        PICKER_HOST_ARG => Ok(Some(CliAction::Host)),
        DIALOG_ENABLE_ARG => {
            let mut dll = None;
            let mut i = 2;
            while i < args.len() {
                match args[i].to_str() {
                    Some("--dll") => {
                        let Some(val) = args.get(i + 1) else {
                            return Err("--dll requires a path".to_owned());
                        };
                        dll = Some(PathBuf::from(val));
                        i += 2;
                    }
                    other => {
                        return Err(format!(
                            "unknown argument for {DIALOG_ENABLE_ARG}: {}",
                            other.unwrap_or("<non-utf8>")
                        ));
                    }
                }
            }
            Ok(Some(CliAction::DialogEnable { dll }))
        }
        DIALOG_DISABLE_ARG => Ok(Some(CliAction::DialogDisable)),
        DIALOG_STATUS_ARG => {
            let json = args[2..].iter().any(|a| a.to_str() == Some("--json"));
            Ok(Some(CliAction::DialogStatus { json }))
        }
        APPLY_SMOOTH_ARG => Ok(Some(CliAction::ApplySmooth)),
        _ => Ok(None),
    }
}

fn parse_pick_args(initial_mode: PickerMode, tail: &[OsString]) -> Result<CliAction, String> {
    let mut req = PickerRequest {
        mode: initial_mode,
        ..PickerRequest::default()
    };
    let mut i = 0;
    while i < tail.len() {
        let flag = tail[i].to_string_lossy();
        match flag.as_ref() {
            "--start" | "--folder" => {
                let Some(val) = tail.get(i + 1) else {
                    return Err(format!("{flag} requires a path"));
                };
                req.start_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--default-dir" => {
                let Some(val) = tail.get(i + 1) else {
                    return Err("--default-dir requires a path".to_owned());
                };
                req.default_dir = Some(PathBuf::from(val));
                i += 2;
            }
            "--title" => {
                let Some(val) = tail.get(i + 1) else {
                    return Err("--title requires text".to_owned());
                };
                req.title = Some(val.to_string_lossy().into_owned());
                i += 2;
            }
            "--ok-label" => {
                let Some(val) = tail.get(i + 1) else {
                    return Err("--ok-label requires text".to_owned());
                };
                req.ok_label = Some(val.to_string_lossy().into_owned());
                i += 2;
            }
            "--cancel-label" => {
                let Some(val) = tail.get(i + 1) else {
                    return Err("--cancel-label requires text".to_owned());
                };
                req.cancel_label = Some(val.to_string_lossy().into_owned());
                i += 2;
            }
            "--default-name" => {
                let Some(val) = tail.get(i + 1) else {
                    return Err("--default-name requires a filename".to_owned());
                };
                req.default_name = Some(val.to_string_lossy().into_owned());
                i += 2;
            }
            "--default-ext" => {
                let Some(val) = tail.get(i + 1) else {
                    return Err("--default-ext requires an extension".to_owned());
                };
                req.default_extension = Some(val.to_string_lossy().into_owned());
                i += 2;
            }
            "--filter" => {
                let Some(val) = tail.get(i + 1) else {
                    return Err("--filter requires \"Name|*.ext;*.ext\"".to_owned());
                };
                let text = val.to_string_lossy();
                let Some(filter) = PickerFilter::parse_cli(&text) else {
                    return Err(format!("invalid --filter specification: {text}"));
                };
                req.filters.push(filter);
                i += 2;
            }
            "--filter-index" => {
                let Some(val) = tail.get(i + 1) else {
                    return Err("--filter-index requires a 1-based number".to_owned());
                };
                let parsed = val
                    .to_string_lossy()
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --filter-index: {}", val.to_string_lossy()))?;
                req.filter_index = parsed.max(1);
                i += 2;
            }
            "--multiple" | "--multi" => {
                req.multiple = true;
                i += 1;
            }
            "--save" => {
                if req.mode == PickerMode::OpenFolder {
                    return Err("--save cannot be combined with --pick-folder".to_owned());
                }
                req.mode = PickerMode::SaveFile;
                req.file_must_exist = false;
                i += 1;
            }
            "--no-overwrite-prompt" => {
                req.overwrite_prompt = false;
                i += 1;
            }
            "--show-hidden" => {
                req.show_hidden = true;
                i += 1;
            }
            "--client-id" => {
                let Some(val) = tail.get(i + 1) else {
                    return Err("--client-id requires an identifier".to_owned());
                };
                req.client_guid = Some(val.to_string_lossy().into_owned());
                i += 2;
            }
            "--owner" => {
                let Some(val) = tail.get(i + 1) else {
                    return Err("--owner requires a numeric window handle".to_owned());
                };
                let raw = val.to_string_lossy();
                let trimmed = raw.trim();
                let parsed = if let Some(hex) = trimmed
                    .strip_prefix("0x")
                    .or_else(|| trimmed.strip_prefix("0X"))
                {
                    isize::from_str_radix(hex, 16)
                } else {
                    trimmed.parse::<isize>()
                }
                .map_err(|_| format!("invalid --owner HWND: {trimmed}"))?;
                req.owner_hwnd = Some(parsed);
                i += 2;
            }
            other => return Err(format!("unknown picker argument: {other}")),
        }
    }
    Ok(CliAction::Pick(req))
}

/// Runs a picker or dialog-shim CLI action, writes JSON/status to stdout, and returns an exit code.
pub(crate) fn run_cli(action: CliAction) -> ExitCode {
    match action {
        CliAction::DialogEnable { dll } => {
            console::attach();
            match platform::sys::dialog_shim_enable(dll.as_deref()) {
                Ok(text) => {
                    console::stdout(&format!("{text}\n"));
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    console::stderr(&format!("error: {err}\n"));
                    ExitCode::FAILURE
                }
            }
        }
        CliAction::DialogDisable => {
            console::attach();
            match platform::sys::dialog_shim_disable() {
                Ok(removed) => {
                    let msg = if removed {
                        "Arke Common Item Dialog shim disabled. Native Windows dialogs restored.\n"
                    } else {
                        "Arke Common Item Dialog shim was already disabled.\n"
                    };
                    console::stdout(msg);
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    console::stderr(&format!("error: {err}\n"));
                    ExitCode::FAILURE
                }
            }
        }
        CliAction::DialogStatus { json } => {
            console::attach();
            match platform::sys::dialog_shim_status(json) {
                Ok(text) => {
                    console::stdout(&format!("{text}\n"));
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    console::stderr(&format!("error: {err}\n"));
                    ExitCode::FAILURE
                }
            }
        }
        CliAction::ApplySmooth => {
            console::attach();
            let Some(path) = crate::settings::default_path() else {
                console::stderr("error: could not locate Arke settings directory\n");
                return ExitCode::FAILURE;
            };
            match crate::settings::apply_smooth_preset(&path) {
                Ok(()) => {
                    console::stdout(&format!(
                        "Applied Smooth glass preset (system theme, Windows accent, live Acrylic blur, accent tint, weight 600, 100% scale) to {}.\nRestart Arke (`arke.exe --quit`) if it is already running.\n",
                        path.display()
                    ));
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    console::stderr(&format!(
                        "error: failed to write {}: {err}\n",
                        path.display()
                    ));
                    ExitCode::FAILURE
                }
            }
        }
        CliAction::Host => run_host_stdio(),
        CliAction::Pick(request) => {
            console::attach();
            let reply = execute_pick(request);
            write_reply(&reply);
            if reply.ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
    }
}

/// Runs `arke.exe --picker-host`: reads one JSON `PickerRequest` line from stdin, runs the picker
/// (reusing resident Arke if alive, else standalone GPUI), and writes one JSON `PickerReply` line
/// to stdout.
fn run_host_stdio() -> ExitCode {
    let mut line = String::new();
    let read = std::io::stdin().lock().read_line(&mut line);
    let reply = match read {
        Ok(0) => PickerReply::fallback("empty picker-host request on stdin"),
        Ok(_) => match serde_json::from_str::<PickerRequest>(line.trim()) {
            Ok(request) => execute_pick(request),
            Err(err) => PickerReply::fallback(format!("invalid picker-host JSON: {err}")),
        },
        Err(err) => PickerReply::fallback(format!("stdin read failed: {err}")),
    };
    write_reply(&reply);
    if reply.ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Executes a pick request: tries the resident Arke process over the local pipe first for fast
/// startup (< 50 ms), and falls back to a standalone GPUI picker window if no resident Arke is
/// running.
fn execute_pick(mut request: PickerRequest) -> PickerReply {
    // Resolve relative start_dir / default_dir against this CLI process's working directory.
    if let Some(dir) = &request.start_dir
        && !dir.is_absolute()
        && let Ok(abs) = std::path::absolute(dir)
    {
        request.start_dir = Some(abs);
    }
    if let Some(dir) = &request.default_dir
        && !dir.is_absolute()
        && let Ok(abs) = std::path::absolute(dir)
    {
        request.default_dir = Some(abs);
    }
    // Fast path: ask the resident Arke over the existing integration API pipe.
    if let Ok(req_json) = serde_json::to_value(&request) {
        let envelope = serde_json::json!({
            "v": api::VERSION,
            "cmd": "pick",
            "request": req_json,
        });
        let text = envelope.to_string();
        if let instance::Asked::Replied(bytes) = instance::ask(&text, INTERACTIVE_PIPE_TIMEOUT)
            && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes)
            && let Some(reply_val) = val.get("result")
            && let Ok(reply) = serde_json::from_value::<PickerReply>(reply_val.clone())
        {
            return reply;
        }
    }
    super::run_standalone(request)
}

fn write_reply(reply: &PickerReply) {
    if let Ok(text) = serde_json::to_string(reply) {
        console::stdout(&format!("{text}\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parses_pick_folder_cli() {
        let action = parse_cli(&os(&[
            "arke.exe",
            "--pick-folder",
            "--start",
            r"C:\Users\me",
            "--title",
            "Choose Project",
            "--multiple",
        ]))
        .unwrap()
        .unwrap();
        let CliAction::Pick(req) = action else {
            panic!("expected Pick");
        };
        assert_eq!(req.mode, PickerMode::OpenFolder);
        assert_eq!(req.start_dir, Some(PathBuf::from(r"C:\Users\me")));
        assert_eq!(req.title.as_deref(), Some("Choose Project"));
        assert!(req.multiple);
    }

    #[test]
    fn parses_pick_file_with_filters_and_save() {
        let action = parse_cli(&os(&[
            "arke.exe",
            "--pick-file",
            "--save",
            "--start",
            "/tmp",
            "--default-name",
            "report",
            "--default-ext",
            "pdf",
            "--filter",
            "PDF Documents|*.pdf",
            "--filter",
            "Images|*.png;*.jpg",
            "--filter-index",
            "2",
            "--owner",
            "0x1234",
            "--client-id",
            "my-editor",
        ]))
        .unwrap()
        .unwrap();
        let CliAction::Pick(req) = action else {
            panic!("expected Pick");
        };
        assert_eq!(req.mode, PickerMode::SaveFile);
        assert!(!req.file_must_exist);
        assert_eq!(req.default_name.as_deref(), Some("report"));
        assert_eq!(req.default_extension.as_deref(), Some("pdf"));
        assert_eq!(req.filters.len(), 2);
        assert_eq!(req.filters[0].name, "PDF Documents");
        assert_eq!(req.filters[1].patterns, ["*.png", "*.jpg"]);
        assert_eq!(req.filter_index, 2);
        assert_eq!(req.owner_hwnd, Some(0x1234));
        assert_eq!(req.client_guid.as_deref(), Some("my-editor"));
    }

    #[test]
    fn parses_dialog_management_commands() {
        assert_eq!(
            parse_cli(&os(&["arke.exe", "--dialog-enable"])).unwrap(),
            Some(CliAction::DialogEnable { dll: None })
        );
        assert_eq!(
            parse_cli(&os(&["arke.exe", "--dialog-enable", "--dll", r"C:\a.dll"])).unwrap(),
            Some(CliAction::DialogEnable {
                dll: Some(PathBuf::from(r"C:\a.dll"))
            })
        );
        assert_eq!(
            parse_cli(&os(&["arke.exe", "--dialog-disable"])).unwrap(),
            Some(CliAction::DialogDisable)
        );
        assert_eq!(
            parse_cli(&os(&["arke.exe", "--dialog-status", "--json"])).unwrap(),
            Some(CliAction::DialogStatus { json: true })
        );
        assert_eq!(
            parse_cli(&os(&["arke.exe", "--picker-host"])).unwrap(),
            Some(CliAction::Host)
        );
        assert_eq!(
            parse_cli(&os(&["arke.exe", "--apply-smooth"])).unwrap(),
            Some(CliAction::ApplySmooth)
        );
        assert_eq!(parse_cli(&os(&["arke.exe", r"C:\Windows"])).unwrap(), None);
    }

    #[test]
    fn rejects_invalid_cli_combinations() {
        assert!(parse_cli(&os(&["arke.exe", "--pick-folder", "--save"])).is_err());
        assert!(parse_cli(&os(&["arke.exe", "--pick-file", "--start"])).is_err());
        assert!(parse_cli(&os(&["arke.exe", "--pick-file", "--owner", "notanumber"])).is_err());
        assert!(parse_cli(&os(&["arke.exe", "--pick-file", "--bogus"])).is_err());
    }
}
