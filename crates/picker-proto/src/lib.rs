// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Shared wire protocol, filter matching, process exclusion rules, and Windows Common Item Dialog
//! constants used by Arke Picker (`arke-app`), its HKCU COM registration (`arke-core`), and the
//! thin Windows COM shim DLL (`arke-dialog-shim`).
//!
//! Kept dependency-light (`serde` + `serde_json` only) so `arke_dialog_shim.dll` stays tiny and
//! fast to load inside host applications.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Windows Common Item Dialog `CLSID_FileOpenDialog`.
pub const CLSID_FILE_OPEN_DIALOG: &str = "{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}";
/// Windows Common Item Dialog `CLSID_FileSaveDialog`.
pub const CLSID_FILE_SAVE_DIALOG: &str = "{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}";
/// Both Common Item Dialog CLSIDs in canonical order.
pub const DIALOG_CLSIDS: [&str; 2] = [CLSID_FILE_OPEN_DIALOG, CLSID_FILE_SAVE_DIALOG];

/// File name of the thin Windows COM in-proc shim DLL, kept beside `arke.exe`.
pub const SHIM_DLL_NAME: &str = "arke_dialog_shim.dll";
/// Registry value marker written under each registered `InProcServer32` key to prove Arke owns it.
pub const SHIM_OWNER_VALUE: &str = "ArkeDialogShim";
/// JSON config file in `%LOCALAPPDATA%\Arke\` read by the shim DLL to find `arke.exe` and its
/// enabled state.
pub const SHIM_CONFIG_FILE: &str = "dialog-shim.json";
/// Environment variable kill switch: any non-empty value other than `"0"` / `"false"` forces the
/// native Windows dialog immediately.
pub const KILL_SWITCH_ENV: &str = "ARKE_NATIVE_DIALOG";
/// File kill switch in `%LOCALAPPDATA%\Arke\`: when present, every loaded shim immediately falls
/// back to the native Windows dialog without restarting apps or editing the registry.
pub const KILL_SWITCH_FILE: &str = "dialog-shim.disabled";
/// Optional user-editable process exclusion list in `%LOCALAPPDATA%\Arke\` (one exe name per line,
/// `#` comments ignored).
pub const EXCLUDE_LIST_FILE: &str = "dialog-shim-exclude.txt";
/// Dedicated size-capped log file in `%LOCALAPPDATA%\Arke\` written by the COM shim DLL.
pub const SHIM_LOG_FILE: &str = "dialog-shim.log";
/// Remembered last folders per client GUID / caller app in `%APPDATA%\Arke\` (or local data dir).
pub const LAST_DIRS_FILE: &str = "picker-last-dirs.json";
/// Internal CLI flag used by the COM shim DLL to launch `arke.exe` as a standalone JSON stdio
/// modal picker host when no resident Arke is running.
pub const PICKER_HOST_ARG: &str = "--picker-host";

/// System and self processes that must always fall back straight to the native Windows dialog to
/// prevent recursion or interfering with critical Windows shell hosts.
pub const DEFAULT_EXCLUDED_PROCESSES: &[&str] = &[
    "arke.exe",
    "explorer.exe",
    "searchhost.exe",
    "shellexperiencehost.exe",
    "startmenuexperiencehost.exe",
    "lockapp.exe",
    "consent.exe",
    "msiexec.exe",
    "regedit.exe",
    "mmc.exe",
    "dllhost.exe",
    "svchost.exe",
    "sihost.exe",
    "taskmgr.exe",
    "winlogon.exe",
];

/// Which kind of item the picker selects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PickerMode {
    /// Choose one or more existing files.
    #[default]
    OpenFile,
    /// Choose one or more folders.
    OpenFolder,
    /// Choose a destination file path to save to (may not exist yet).
    SaveFile,
}

impl PickerMode {
    /// Whether this mode picks folders rather than files.
    pub const fn is_folder(self) -> bool {
        matches!(self, Self::OpenFolder)
    }

    /// Whether this mode saves a file (shows a filename input and optional overwrite confirmation).
    pub const fn is_save(self) -> bool {
        matches!(self, Self::SaveFile)
    }
}

/// One file-type filter choice (e.g. `"Images"` -> `["*.png", "*.jpg"]`), matching Windows'
/// `COMDLG_FILTERSPEC`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickerFilter {
    /// Display name shown in the filter dropdown (e.g. `"Images (*.png, *.jpg)"`).
    pub name: String,
    /// Semicolon-separated glob patterns split into individual patterns (e.g. `["*.png", "*.jpg"]`).
    pub patterns: Vec<String>,
}

impl PickerFilter {
    /// Builds a filter from a display name and a semicolon-separated pattern spec such as
    /// `"*.png;*.jpg"`.
    pub fn from_pair(name: impl Into<String>, spec: &str) -> Self {
        let patterns = split_patterns(spec);
        let name = name.into();
        let name = if name.trim().is_empty() {
            patterns.join("; ")
        } else {
            name
        };
        Self { name, patterns }
    }

    /// Parses a CLI filter string in `"Name|*.ext;*.ext"` form (or bare `"*.ext;*.ext"`).
    pub fn parse_cli(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let (name, spec) = match trimmed.split_once('|') {
            Some((name, spec)) => (name.trim(), spec.trim()),
            None => (trimmed, trimmed),
        };
        let patterns = split_patterns(spec);
        if patterns.is_empty() {
            return None;
        }
        let display = if name.is_empty() {
            patterns.join("; ")
        } else {
            name.to_owned()
        };
        Some(Self {
            name: display,
            patterns,
        })
    }

    /// Whether this filter accepts every file (`*` or `*.*`).
    pub fn matches_all(&self) -> bool {
        self.patterns.is_empty()
            || self
                .patterns
                .iter()
                .any(|p| matches!(p.trim(), "*" | "*.*"))
    }

    /// Whether `file_name` (the leaf name, not a full path) satisfies any pattern in this filter.
    pub fn matches_file_name(&self, file_name: &str) -> bool {
        if self.matches_all() {
            return true;
        }
        let lower = file_name.to_lowercase();
        self.patterns
            .iter()
            .any(|pattern| glob_matches(&pattern.to_lowercase(), &lower))
    }

    /// First concrete extension in this filter (without a leading dot, e.g. `"png"` for
    /// `"*.png;*.jpg"`), used when appending an extension in Save mode. Returns `None` for
    /// wildcard-only filters like `"*.*"`.
    pub fn default_extension(&self) -> Option<&str> {
        for pattern in &self.patterns {
            let trimmed = pattern.trim();
            if let Some(ext) = trimmed.strip_prefix("*.")
                && !ext.is_empty()
                && !ext.contains(['*', '?', '.', '/', '\\'])
            {
                return Some(ext);
            }
        }
        None
    }

    /// Formats the patterns back as a Windows semicolon-separated spec (`"*.png;*.jpg"`).
    pub fn spec_string(&self) -> String {
        if self.patterns.is_empty() {
            "*.*".to_owned()
        } else {
            self.patterns.join(";")
        }
    }
}

fn split_patterns(spec: &str) -> Vec<String> {
    spec.split([';', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Simple case-folded glob matcher supporting `*` and `?` over Unicode scalar values.
fn glob_matches(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star_pat: Option<usize> = None;
    let mut star_text = 0usize;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pat = Some(pi);
            pi += 1;
            star_text = ti;
        } else if let Some(sp) = star_pat {
            pi = sp + 1;
            star_text += 1;
            ti = star_text;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Full specification of one Arke Picker invocation, shared across CLI, integration API, and the
/// Windows Common Item Dialog COM shim.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Maps directly to standard IFileDialog option flags"
)]
pub struct PickerRequest {
    /// Open file(s), select folder(s), or save a file.
    #[serde(default)]
    pub mode: PickerMode,
    /// Optional custom window title (defaults to "Open", "Select Folder", or "Save As").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional custom confirm button label (from `IFileDialog::SetOkButtonLabel` or `--ok-label`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok_label: Option<String>,
    /// Optional custom cancel button label (from `IFileDialog2::SetCancelButtonLabel`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_label: Option<String>,
    /// Optional filename field label (from `IFileDialog::SetFileNameLabel`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name_label: Option<String>,
    /// Forced initial folder (`SetFolder` / `--start`). Takes precedence over remembered location.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_dir: Option<PathBuf>,
    /// Fallback initial folder (`SetDefaultFolder`) used when no remembered location exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_dir: Option<PathBuf>,
    /// Initial filename (`SetFileName` / `--default-name`), primarily for Save mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_name: Option<String>,
    /// Default extension without a leading dot (`SetDefaultExtension` / `--default-ext`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_extension: Option<String>,
    /// Allow choosing more than one item (`FOS_ALLOWMULTISELECT` / `--multiple`).
    #[serde(default)]
    pub multiple: bool,
    /// Ask for confirmation before overwriting an existing file in Save mode (`FOS_OVERWRITEPROMPT`).
    #[serde(default = "default_true")]
    pub overwrite_prompt: bool,
    /// Require the chosen file to exist in Open mode (`FOS_FILEMUSTEXIST`).
    #[serde(default = "default_true")]
    pub file_must_exist: bool,
    /// Require the parent folder to exist (`FOS_PATHMUSTEXIST`).
    #[serde(default = "default_true")]
    pub path_must_exist: bool,
    /// Force showing hidden files even when the user normally hides them (`FOS_FORCESHOWHIDDEN`).
    #[serde(default)]
    pub show_hidden: bool,
    /// File-type filters (`SetFileTypes` / `--filter`). Ignored in folder-pick mode.
    #[serde(default)]
    pub filters: Vec<PickerFilter>,
    /// 1-based active filter index (`SetFileTypeIndex`, clamped to `1..=filters.len()`).
    #[serde(default = "default_filter_index")]
    pub filter_index: usize,
    /// Client persistence GUID (`SetClientGuid` / `--client-id`) for remembering the last folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_guid: Option<String>,
    /// Extra custom sidebar places added by the caller (`IFileDialog::AddPlace`).
    #[serde(default)]
    pub custom_places: Vec<PathBuf>,
    /// Optional Win32 owner window handle (`HWND`) for modal centering and focus return.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_hwnd: Option<isize>,
    /// Optional calling executable name (for diagnostics and per-app last-folder persistence).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_process: Option<String>,
}

const fn default_true() -> bool {
    true
}

const fn default_filter_index() -> usize {
    1
}

impl Default for PickerRequest {
    fn default() -> Self {
        Self {
            mode: PickerMode::OpenFile,
            title: None,
            ok_label: None,
            cancel_label: None,
            file_name_label: None,
            start_dir: None,
            default_dir: None,
            default_name: None,
            default_extension: None,
            multiple: false,
            overwrite_prompt: true,
            file_must_exist: true,
            path_must_exist: true,
            show_hidden: false,
            filters: Vec::new(),
            filter_index: 1,
            client_guid: None,
            custom_places: Vec::new(),
            owner_hwnd: None,
            caller_process: None,
        }
    }
}

impl PickerRequest {
    /// Persistence key for remembering the last visited folder across invocations.
    pub fn memory_key(&self) -> String {
        if let Some(guid) = self.client_guid.as_deref().map(str::trim)
            && !guid.is_empty()
        {
            return format!("guid:{}", guid.to_ascii_lowercase());
        }
        if let Some(app) = self.caller_process.as_deref().map(str::trim)
            && !app.is_empty()
        {
            return format!("app:{}", app.to_ascii_lowercase());
        }
        match self.mode {
            PickerMode::OpenFile => "default:open_file".to_owned(),
            PickerMode::OpenFolder => "default:open_folder".to_owned(),
            PickerMode::SaveFile => "default:save_file".to_owned(),
        }
    }

    /// 0-based active filter index, or `None` when no filters were supplied.
    pub fn active_filter_zero_based(&self) -> Option<usize> {
        if self.filters.is_empty() {
            return None;
        }
        Some(
            self.filter_index
                .saturating_sub(1)
                .min(self.filters.len() - 1),
        )
    }

    /// Resolves a Save filename by appending the active filter's concrete extension (or
    /// `default_extension`) when `raw_name` has no extension of its own.
    pub fn resolve_save_name(&self, raw_name: &str, active_filter_1based: usize) -> String {
        let trimmed = raw_name.trim();
        if trimmed.is_empty() {
            return String::new();
        }
        let path = Path::new(trimmed);
        if path.extension().is_some() {
            return trimmed.to_owned();
        }
        let filter_ext = active_filter_1based
            .checked_sub(1)
            .and_then(|ix| self.filters.get(ix))
            .and_then(PickerFilter::default_extension);
        let fallback_ext = self
            .default_extension
            .as_deref()
            .map(|e| e.trim().trim_start_matches('.'))
            .filter(|e| !e.is_empty());
        match filter_ext.or(fallback_ext) {
            Some(ext) => format!("{trimmed}.{ext}"),
            None => trimmed.to_owned(),
        }
    }
}

/// JSON reply returned by Arke Picker over stdout (`--pick-file`/`--pick-folder`), `--picker-host`,
/// or `--api` `"cmd": "pick"`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickerReply {
    /// `true` when the user confirmed a selection (`!cancelled && !fallback && error.is_none()`).
    pub ok: bool,
    /// `true` when the user cancelled or closed the picker window (`ERROR_CANCELLED`).
    pub cancelled: bool,
    /// `true` when Arke asks the COM shim to transparently fall back to the native Windows dialog.
    #[serde(default)]
    pub fallback: bool,
    /// Selected absolute paths (1 item for single-select / Save, 1+ for multi-select).
    #[serde(default)]
    pub paths: Vec<PathBuf>,
    /// Final active folder when the picker closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<PathBuf>,
    /// 1-based filter index active when the user confirmed (returned by `GetFileTypeIndex`).
    #[serde(default = "default_filter_index")]
    pub filter_index: usize,
    /// Human-readable error message when `ok == false && !cancelled`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl PickerReply {
    /// User confirmed one or more paths.
    pub fn chosen(paths: Vec<PathBuf>, folder: Option<PathBuf>, filter_index: usize) -> Self {
        Self {
            ok: true,
            cancelled: false,
            fallback: false,
            paths,
            folder,
            filter_index: filter_index.max(1),
            error: None,
        }
    }

    /// User cancelled or dismissed the picker.
    pub const fn cancelled() -> Self {
        Self {
            ok: false,
            cancelled: true,
            fallback: false,
            paths: Vec::new(),
            folder: None,
            filter_index: 1,
            error: None,
        }
    }

    /// Ask the caller (COM shim) to fall back to the native Windows Common Item Dialog.
    pub fn fallback(reason: impl Into<String>) -> Self {
        Self {
            ok: false,
            cancelled: false,
            fallback: true,
            paths: Vec::new(),
            folder: None,
            filter_index: 1,
            error: Some(reason.into()),
        }
    }

    /// Picker failed with an error.
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            cancelled: false,
            fallback: false,
            paths: Vec::new(),
            folder: None,
            filter_index: 1,
            error: Some(message.into()),
        }
    }
}

/// Configuration written to `%LOCALAPPDATA%\Arke\dialog-shim.json` by `arke --dialog-enable` and
/// read by `arke_dialog_shim.dll`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogShimConfig {
    /// Master toggle checked by the shim before invoking Arke.
    pub enabled: bool,
    /// Full path to `arke.exe`.
    pub arke_exe: PathBuf,
    /// Full path to `arke_dialog_shim.dll`.
    pub shim_dll: PathBuf,
}

/// Whether `env_val` activates the [`KILL_SWITCH_ENV`] bypass.
pub fn env_kill_switch_active(env_val: Option<&str>) -> bool {
    let Some(val) = env_val.map(str::trim) else {
        return false;
    };
    !val.is_empty()
        && !val.eq_ignore_ascii_case("0")
        && !val.eq_ignore_ascii_case("false")
        && !val.eq_ignore_ascii_case("off")
        && !val.eq_ignore_ascii_case("no")
}

/// Parses an optional user exclusion list file (`dialog-shim-exclude.txt`), ignoring empty lines
/// and `#` comments.
pub fn parse_exclude_list(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_ascii_lowercase)
        .collect()
}

/// Whether `process_name` (leaf `.exe` name, case-insensitive) must always bypass the Arke picker
/// and fall back to the native Windows dialog.
pub fn is_process_excluded(process_name: &str, extra_exclusions: &[String]) -> bool {
    let leaf = process_name
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(process_name)
        .trim()
        .to_ascii_lowercase();
    if leaf.is_empty() {
        return false;
    }
    DEFAULT_EXCLUDED_PROCESSES.contains(&leaf.as_str())
        || extra_exclusions
            .iter()
            .any(|entry| entry.eq_ignore_ascii_case(&leaf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_parsing_and_matching() {
        let images = PickerFilter::parse_cli("Images|*.png;*.jpg;*.jpeg").unwrap();
        assert_eq!(images.name, "Images");
        assert_eq!(images.patterns, ["*.png", "*.jpg", "*.jpeg"]);
        assert!(images.matches_file_name("photo.PNG"));
        assert!(images.matches_file_name("cat.jpg"));
        assert!(!images.matches_file_name("notes.txt"));
        assert_eq!(images.default_extension(), Some("png"));

        let all = PickerFilter::parse_cli("All files|*.*").unwrap();
        assert!(all.matches_all());
        assert!(all.matches_file_name("anything.bin"));
        assert_eq!(all.default_extension(), None);

        let bare = PickerFilter::parse_cli("*.rs;*.toml").unwrap();
        assert_eq!(bare.patterns, ["*.rs", "*.toml"]);
        assert!(bare.matches_file_name("Cargo.toml"));
        assert!(bare.matches_file_name("main.rs"));
        assert!(!bare.matches_file_name("main.py"));
    }

    #[test]
    fn save_name_appends_extension_when_missing() {
        let req = PickerRequest {
            mode: PickerMode::SaveFile,
            default_extension: Some("txt".to_owned()),
            filters: vec![
                PickerFilter::from_pair("Markdown", "*.md"),
                PickerFilter::from_pair("All Files", "*.*"),
            ],
            ..PickerRequest::default()
        };
        assert_eq!(req.resolve_save_name("notes", 1), "notes.md");
        assert_eq!(req.resolve_save_name("notes", 2), "notes.txt");
        assert_eq!(req.resolve_save_name("notes.json", 1), "notes.json");
        assert_eq!(req.resolve_save_name("  ", 1), "");
    }

    #[test]
    fn kill_switch_and_process_exclusions() {
        assert!(!env_kill_switch_active(None));
        assert!(!env_kill_switch_active(Some("")));
        assert!(!env_kill_switch_active(Some("0")));
        assert!(!env_kill_switch_active(Some("false")));
        assert!(env_kill_switch_active(Some("1")));
        assert!(env_kill_switch_active(Some("true")));

        let extra = parse_exclude_list("# comment\nPhotoshop.exe\n\n  blender.exe ");
        assert_eq!(extra, ["photoshop.exe", "blender.exe"]);
        assert!(is_process_excluded(
            "C:\\Program Files\\Arke\\Arke.exe",
            &extra
        ));
        assert!(is_process_excluded("explorer.exe", &extra));
        assert!(is_process_excluded("Photoshop.exe", &extra));
        assert!(!is_process_excluded("chrome.exe", &extra));
        assert!(!is_process_excluded("Code.exe", &extra));
    }

    #[test]
    fn request_and_reply_round_trip() {
        let req = PickerRequest {
            mode: PickerMode::OpenFile,
            title: Some("Pick Media".to_owned()),
            multiple: true,
            filters: vec![PickerFilter::from_pair("Video", "*.mkv;*.mp4")],
            filter_index: 1,
            start_dir: Some(PathBuf::from(r"C:\Users\me\Videos")),
            client_guid: Some("{11111111-2222-3333-4444-555555555555}".to_owned()),
            ..PickerRequest::default()
        };
        let encoded = serde_json::to_string(&req).unwrap();
        let decoded: PickerRequest = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, req);

        let reply = PickerReply::chosen(
            vec![PathBuf::from(r"C:\Users\me\Videos\clip.mkv")],
            Some(PathBuf::from(r"C:\Users\me\Videos")),
            1,
        );
        let back: PickerReply =
            serde_json::from_str(&serde_json::to_string(&reply).unwrap()).unwrap();
        assert_eq!(back, reply);
        assert!(back.ok && !back.cancelled && !back.fallback);
    }
}
