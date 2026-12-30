// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Platform-independent COM dialog state tracking and Windows `FILEOPENDIALOGOPTIONS` bitflag
//! conversion into [`PickerRequest`]. Kept separate from Win32 calls so every mapping rule is
//! unit-tested on both Linux and Windows.

use std::path::PathBuf;

use arke_picker_proto::{PickerFilter, PickerMode, PickerRequest};

/// Standard Win32 `FILEOPENDIALOGOPTIONS` bit constants (`ShObjIdl_core.h`).
pub mod fos {
    /// Prompt before overwriting an existing file in Save mode.
    pub const OVERWRITEPROMPT: u32 = 0x0000_0002;
    /// Pick folders instead of files.
    pub const PICKFOLDERS: u32 = 0x0000_0020;
    /// Return only file-system items.
    pub const FORCEFILESYSTEM: u32 = 0x0000_0040;
    /// Allow selecting multiple items in Open mode.
    pub const ALLOWMULTISELECT: u32 = 0x0000_0200;
    /// Parent folder must exist.
    pub const PATHMUSTEXIST: u32 = 0x0000_0800;
    /// Chosen file must exist.
    pub const FILEMUSTEXIST: u32 = 0x0000_1000;
    /// Do not return read-only items.
    pub const NOREADONLYRETURN: u32 = 0x0000_8000;
    /// Force showing hidden and system items.
    pub const FORCESHOWHIDDEN: u32 = 0x1000_0000;
}

/// Which Common Item Dialog CLSID was instantiated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogKind {
    /// `CLSID_FileOpenDialog` (`{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}`).
    Open,
    /// `CLSID_FileSaveDialog` (`{C0B4E2F3-BA21-4773-8DBA-335EC946EB8B}`).
    Save,
}

impl DialogKind {
    /// Default `FILEOPENDIALOGOPTIONS` matching Windows' Common Item Dialog defaults.
    pub const fn default_options(self) -> u32 {
        match self {
            Self::Open => fos::PATHMUSTEXIST | fos::FILEMUSTEXIST,
            Self::Save => fos::OVERWRITEPROMPT | fos::PATHMUSTEXIST | fos::NOREADONLYRETURN,
        }
    }

    /// Short human-readable label for diagnostic logs.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Open => "FileOpenDialog",
            Self::Save => "FileSaveDialog",
        }
    }
}

/// Recorded state accumulated via `IFileDialog` / `IFileDialog2` setters prior to `Show()`.
#[derive(Clone, Debug)]
pub struct RecordedDialog {
    /// Open vs Save dialog class.
    pub kind: DialogKind,
    /// Current `FILEOPENDIALOGOPTIONS` bitmask.
    pub options: u32,
    /// Custom window title (`SetTitle`).
    pub title: Option<String>,
    /// Custom confirm button label (`SetOkButtonLabel`).
    pub ok_label: Option<String>,
    /// Custom cancel button label (`IFileDialog2::SetCancelButtonLabel`).
    pub cancel_label: Option<String>,
    /// Custom filename field label (`SetFileNameLabel`).
    pub file_name_label: Option<String>,
    /// File-type filters (`SetFileTypes`), preserved as `(name, spec)` pairs for native replay.
    pub filters: Vec<(String, String)>,
    /// 1-based active filter index (`SetFileTypeIndex`).
    pub filter_index: u32,
    /// Default extension without dot (`SetDefaultExtension`).
    pub default_extension: Option<String>,
    /// Initial file name (`SetFileName` or `SetSaveAsItem`).
    pub file_name: Option<String>,
    /// Forced initial filesystem folder (`SetFolder`), if any.
    pub start_dir: Option<PathBuf>,
    /// Default initial filesystem folder (`SetDefaultFolder`), if any.
    pub default_dir: Option<PathBuf>,
    /// Extra sidebar places (`AddPlace`) that resolved to filesystem folders.
    pub custom_places: Vec<PathBuf>,
    /// Client persistence GUID string (`SetClientGuid`).
    pub client_guid: Option<String>,
    /// Set when the caller passed a non-filesystem folder or used an unsupported COM feature,
    /// forcing transparent fallback to the native Windows dialog.
    pub fallback_reason: Option<String>,
}

impl RecordedDialog {
    /// Creates a fresh recorded dialog with standard Windows default options.
    pub const fn new(kind: DialogKind) -> Self {
        Self {
            kind,
            options: kind.default_options(),
            title: None,
            ok_label: None,
            cancel_label: None,
            file_name_label: None,
            filters: Vec::new(),
            filter_index: 1,
            default_extension: None,
            file_name: None,
            start_dir: None,
            default_dir: None,
            custom_places: Vec::new(),
            client_guid: None,
            fallback_reason: None,
        }
    }

    /// Converts the recorded COM dialog state into a [`PickerRequest`] for Arke Picker.
    pub fn to_picker_request(
        &self,
        owner_hwnd: Option<isize>,
        caller_process: Option<String>,
    ) -> PickerRequest {
        let mode = match self.kind {
            DialogKind::Save => PickerMode::SaveFile,
            DialogKind::Open if (self.options & fos::PICKFOLDERS) != 0 => PickerMode::OpenFolder,
            DialogKind::Open => PickerMode::OpenFile,
        };
        let filters = self
            .filters
            .iter()
            .map(|(name, spec)| PickerFilter::from_pair(name, spec))
            .collect();
        PickerRequest {
            mode,
            title: self.title.clone(),
            ok_label: self.ok_label.clone(),
            cancel_label: self.cancel_label.clone(),
            file_name_label: self.file_name_label.clone(),
            start_dir: self.start_dir.clone(),
            default_dir: self.default_dir.clone(),
            default_name: self.file_name.clone(),
            default_extension: self.default_extension.clone(),
            multiple: self.kind == DialogKind::Open && (self.options & fos::ALLOWMULTISELECT) != 0,
            overwrite_prompt: (self.options & fos::OVERWRITEPROMPT) != 0,
            file_must_exist: (self.options & fos::FILEMUSTEXIST) != 0,
            path_must_exist: (self.options & fos::PATHMUSTEXIST) != 0,
            show_hidden: (self.options & fos::FORCESHOWHIDDEN) != 0,
            filters,
            filter_index: usize::try_from(self.filter_index.max(1)).unwrap_or(1),
            client_guid: self.client_guid.clone(),
            custom_places: self.custom_places.clone(),
            owner_hwnd,
            caller_process,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_open_folder_and_multiselect_options() {
        let mut rec = RecordedDialog::new(DialogKind::Open);
        rec.options |= fos::PICKFOLDERS | fos::ALLOWMULTISELECT | fos::FORCESHOWHIDDEN;
        rec.title = Some("Select Project Roots".to_owned());
        rec.start_dir = Some(PathBuf::from(r"C:\Projects"));
        let req = rec.to_picker_request(Some(0x5678), Some("Code.exe".to_owned()));
        assert_eq!(req.mode, PickerMode::OpenFolder);
        assert!(req.multiple);
        assert!(req.show_hidden);
        assert_eq!(req.title.as_deref(), Some("Select Project Roots"));
        assert_eq!(req.owner_hwnd, Some(0x5678));
        assert_eq!(req.caller_process.as_deref(), Some("Code.exe"));
    }

    #[test]
    fn maps_save_dialog_filters_and_defaults() {
        let mut rec = RecordedDialog::new(DialogKind::Save);
        rec.filters = vec![
            ("PNG Image".to_owned(), "*.png".to_owned()),
            ("JPEG Image".to_owned(), "*.jpg;*.jpeg".to_owned()),
        ];
        rec.filter_index = 2;
        rec.file_name = Some("screenshot".to_owned());
        rec.default_extension = Some("png".to_owned());
        let req = rec.to_picker_request(None, None);
        assert_eq!(req.mode, PickerMode::SaveFile);
        assert!(req.overwrite_prompt);
        assert!(!req.multiple);
        assert_eq!(req.filter_index, 2);
        assert_eq!(req.filters.len(), 2);
        assert_eq!(req.filters[1].patterns, ["*.jpg", "*.jpeg"]);
        assert_eq!(
            req.resolve_save_name("screenshot", req.filter_index),
            "screenshot.jpg"
        );
    }
}
