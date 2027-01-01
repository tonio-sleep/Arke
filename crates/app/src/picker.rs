// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Arke Picker: a fast, keyboard-first modal file, folder, and save picker built with Arke's
//! theme, components, and background `DirService`.
//!
//! Used by:
//! - CLI: `arke --pick-file` / `arke --pick-folder`
//! - Integration API: `{"v":1,"cmd":"pick",...}` over `--api` / resident pipe
//! - Reversible Windows Common Item Dialog COM shim (`arke_dialog_shim.dll`) via resident pipe or
//!   `arke --picker-host`

pub(crate) mod cli;
mod view;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use arke_core::dialog_shim::{LAST_DIRS_FILE, PickerMode, PickerReply, PickerRequest};
use arke_core::filetype::{FileKind, file_kind};
use arke_core::{
    DirService, Entry, Gen, IoEvent, ListOptions, SearchHit, SearchResults, SearchService,
    SortColumn, SortSpec,
};
use gpui::{
    App, AppContext as _, Bounds, ClipboardItem, Context, Entity, FocusHandle, Focusable,
    KeyBinding, Pixels, ScrollStrategy, Subscription, TitlebarOptions, UniformListScrollHandle,
    Window, WindowBounds, WindowHandle, WindowOptions, actions, px, size,
};
use serde::{Deserialize, Serialize};

use crate::assets::{Assets, Icon};
use crate::explorer::Services;
use crate::media::MediaStore;
use crate::settings::SettingsStore;
use crate::shell::{FileOp, KnownFolder, Place, PlaceKind, WindowRef, window_ref};
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

const PICKER_PREFS_FILE: &str = "picker-prefs.json";

actions!(
    arke_picker,
    [
        PickerMoveUp,
        PickerMoveDown,
        PickerMoveLeft,
        PickerExtendUp,
        PickerExtendDown,
        PickerMoveHome,
        PickerMoveEnd,
        PickerPageUp,
        PickerPageDown,
        PickerEnter,
        PickerOpenSelectedFolder,
        PickerGoUp,
        PickerBack,
        PickerForward,
        PickerRefresh,
        PickerEditPath,
        PickerFocusFilter,
        PickerToggleDeepSearch,
        PickerToggleHidden,
        PickerViewDetails,
        PickerViewGrid,
        PickerCopyPath,
        PickerNewFolder,
        PickerSelectAll,
        PickerTogglePreview,
        PickerConfirm,
        PickerCancel,
    ]
);

pub(super) const CONTEXT: &str = "ArkePicker";
pub(super) const LIST_CONTEXT: &str = "ArkePickerList";
const PAGE_STEP: usize = 12;

/// Registers keyboard shortcuts for the Arke Picker modal window.
///
/// Global picker shortcuts live in [`CONTEXT`] (`"ArkePicker"`) and avoid colliding with
/// `TextInput` editing keys. List-navigation/editing keys (`backspace`, `left`, `right`, `home`,
/// `end`, `enter`, `ctrl-a`, `ctrl-c`) live exclusively in [`LIST_CONTEXT`] (`"ArkePickerList"`)
/// so typing and all `Ctrl` text commands always work cleanly inside every picker text box.
pub(crate) fn bind_keys(cx: &mut App) {
    let root = Some(CONTEXT);
    let list = Some(LIST_CONTEXT);
    cx.bind_keys([
        // Global picker shortcuts (safe alongside focused TextInputs).
        KeyBinding::new("up", PickerMoveUp, root),
        KeyBinding::new("down", PickerMoveDown, root),
        KeyBinding::new("pageup", PickerPageUp, root),
        KeyBinding::new("pagedown", PickerPageDown, root),
        KeyBinding::new("ctrl-enter", PickerConfirm, root),
        KeyBinding::new("alt-up", PickerGoUp, root),
        KeyBinding::new("alt-left", PickerBack, root),
        KeyBinding::new("alt-right", PickerForward, root),
        KeyBinding::new("f5", PickerRefresh, root),
        KeyBinding::new("ctrl-l", PickerEditPath, root),
        KeyBinding::new("alt-d", PickerEditPath, root),
        KeyBinding::new("f4", PickerEditPath, root),
        KeyBinding::new("ctrl-f", PickerFocusFilter, root),
        KeyBinding::new("ctrl-k", PickerToggleDeepSearch, root),
        KeyBinding::new("ctrl-shift-n", PickerNewFolder, root),
        KeyBinding::new("ctrl-h", PickerToggleHidden, root),
        KeyBinding::new("alt-p", PickerTogglePreview, root),
        KeyBinding::new("ctrl-1", PickerViewDetails, root),
        KeyBinding::new("ctrl-2", PickerViewGrid, root),
        KeyBinding::new("ctrl-shift-c", PickerCopyPath, root),
        KeyBinding::new("escape", PickerCancel, root),
        // File-list-only shortcuts (never steal Backspace/Ctrl+A/Ctrl+C/arrows/Enter from inputs).
        KeyBinding::new("left", PickerMoveLeft, list),
        KeyBinding::new("right", PickerOpenSelectedFolder, list),
        KeyBinding::new("shift-up", PickerExtendUp, list),
        KeyBinding::new("shift-down", PickerExtendDown, list),
        KeyBinding::new("home", PickerMoveHome, list),
        KeyBinding::new("end", PickerMoveEnd, list),
        KeyBinding::new("enter", PickerEnter, list),
        KeyBinding::new("backspace", PickerGoUp, list),
        KeyBinding::new("ctrl-a", PickerSelectAll, list),
        KeyBinding::new("ctrl-c", PickerCopyPath, list),
    ]);
}

/// Display layout for items in Arke Picker: crisp sortable details list or visual thumbnail grid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PickerViewMode {
    #[default]
    Details,
    Grid,
}

/// Quick one-click kind filter pills shown during search / deep search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum PickerKindFilter {
    #[default]
    All,
    Folders,
    Images,
    Videos,
    Audio,
    Documents,
    Code,
    Archives,
}

impl PickerKindFilter {
    pub(super) const ALL: [Self; 8] = [
        Self::All,
        Self::Folders,
        Self::Images,
        Self::Videos,
        Self::Audio,
        Self::Documents,
        Self::Code,
        Self::Archives,
    ];

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Folders => "Folders",
            Self::Images => "Images",
            Self::Videos => "Videos",
            Self::Audio => "Audio",
            Self::Documents => "Docs",
            Self::Code => "Code",
            Self::Archives => "Archives",
        }
    }

    pub(super) fn matches(self, entry: &Entry) -> bool {
        match self {
            Self::All => true,
            Self::Folders => entry.is_dir_like(),
            Self::Images => !entry.is_dir_like() && matches!(file_kind(entry), FileKind::Image),
            Self::Videos => !entry.is_dir_like() && matches!(file_kind(entry), FileKind::Video),
            Self::Audio => !entry.is_dir_like() && matches!(file_kind(entry), FileKind::Audio),
            Self::Documents => {
                !entry.is_dir_like()
                    && matches!(
                        file_kind(entry),
                        FileKind::Document
                            | FileKind::Pdf
                            | FileKind::Spreadsheet
                            | FileKind::Presentation
                    )
            }
            Self::Code => {
                !entry.is_dir_like() && matches!(file_kind(entry), FileKind::Code | FileKind::Text)
            }
            Self::Archives => !entry.is_dir_like() && matches!(file_kind(entry), FileKind::Archive),
        }
    }
}

/// Unified view over either a normal folder entry or a recursive Deep Search hit.
pub(super) struct PickerItem<'a> {
    pub(super) entry: &'a Entry,
    pub(super) full_path: PathBuf,
    pub(super) parent_dir: PathBuf,
    pub(super) rel_dir: Option<String>,
    pub(super) snippet: Option<&'a str>,
}

/// Callback invoked at most once when the picker finishes (confirmed, cancelled, or window closed).
type DoneCallback = Box<dyn FnOnce(PickerReply) + 'static>;

/// One sidebar shortcut entry (Favorite, Known Place, Drive, Custom Place, or Recent).
#[derive(Clone, Debug)]
pub(super) struct SidebarItem {
    pub(super) label: String,
    pub(super) path: PathBuf,
    pub(super) icon: Icon,
}

/// Pending Save overwrite prompt when `FOS_OVERWRITEPROMPT` is active and the target exists.
#[derive(Clone, Debug)]
pub(super) struct OverwritePrompt {
    pub(super) name: String,
}

/// Navigation mode for the picker's internal back/forward history stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PickerNav {
    /// Push previous folder onto back stack and clear forward stack.
    Push,
    /// Replace without changing history stacks (initial load / refresh).
    Replace,
    /// Stepping backward.
    Back,
    /// Stepping forward.
    Forward,
}

/// Modal GPUI view implementing the Arke Picker.
pub(crate) struct PickerView {
    pub(super) request: PickerRequest,
    pub(super) services: Services,
    pub(super) media: Entity<MediaStore>,
    pub(super) dir_service: DirService,
    pub(super) search_service: SearchService,
    pub(super) current_dir: PathBuf,
    pub(super) entries: Arc<Vec<Entry>>,
    pub(super) back_stack: Vec<PathBuf>,
    pub(super) forward_stack: Vec<PathBuf>,
    pub(super) generation: Gen,
    pub(super) loading: bool,
    pub(super) load_error: Option<String>,
    pub(super) status_error: Option<String>,
    pub(super) status_notice: Option<String>,
    /// Filtered indices into `self.entries` matching search query + active file filter.
    pub(super) visible: Vec<usize>,
    /// Whether recursive subfolder Deep Search is enabled in the search bar.
    pub(super) deep_search: bool,
    /// Generation of the active recursive Deep Search query.
    pub(super) deep_gen: Gen,
    /// Root & hidden flag currently being walked by `search_service`.
    pub(super) deep_root: Option<(PathBuf, bool)>,
    /// Latest raw streaming snapshot from `search_service`.
    pub(super) deep_results: Option<SearchResults>,
    /// Filtered deep-search hits respecting folder-only mode, dialog file filters, and kind chip.
    pub(super) deep_hits: Vec<Arc<SearchHit>>,
    /// Active quick kind filter pill (`All`, `Folders`, `Images`, `Videos`, `Docs`, `Code`, ...).
    pub(super) kind_filter: PickerKindFilter,
    /// Cursor index into the active list (`self.deep_hits` when deep search has a query, else `self.visible`).
    pub(super) cursor: Option<usize>,
    /// Anchor index into the active list for Shift-range selection.
    pub(super) anchor: Option<usize>,
    /// Selected indices into the active list.
    pub(super) selected: HashSet<usize>,
    /// Active 0-based filter index into `self.request.filters`.
    pub(super) active_filter: usize,
    /// Whether the filter dropdown popover is open.
    pub(super) filter_menu_open: bool,
    /// Active sort specification (column, direction, folders-first).
    pub(super) sort: SortSpec,
    /// Whether hidden files are shown in this picker session.
    pub(super) show_hidden: bool,
    /// Whether the sort options popover is open.
    pub(super) sort_menu_open: bool,
    /// Details list vs visual thumbnail grid.
    pub(super) view_mode: PickerViewMode,
    /// Whether the right-side live preview glass island is visible.
    pub(super) preview_open: bool,
    /// Whether the path bar is currently in inline-edit mode.
    pub(super) editing_path: bool,
    /// Whether the inline New Folder bar is open.
    pub(super) creating_folder: bool,
    /// Pending overwrite confirmation in Save mode.
    pub(super) overwrite: Option<OverwritePrompt>,
    pub(super) quick_places: Vec<SidebarItem>,
    pub(super) drives: Vec<SidebarItem>,
    pub(super) favorites: Vec<SidebarItem>,
    pub(super) recents: Vec<SidebarItem>,
    pub(super) list_focus: FocusHandle,
    pub(super) scroll: UniformListScrollHandle,
    pub(super) list_width: Rc<Cell<Pixels>>,
    pub(super) path_input: Entity<TextInput>,
    pub(super) filter_input: Entity<TextInput>,
    pub(super) name_input: Entity<TextInput>,
    pub(super) new_folder_input: Entity<TextInput>,
    pub(super) _subscriptions: Vec<Subscription>,
    done: Option<DoneCallback>,
    finished: Arc<AtomicBool>,
    persist_last_dir: bool,
    opened_at: Instant,
}

impl Focusable for PickerView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.list_focus.clone()
    }
}

impl Drop for PickerView {
    fn drop(&mut self) {
        self.search_service.stop();
        if !self.finished.swap(true, Ordering::AcqRel)
            && let Some(done) = self.done.take()
        {
            done(PickerReply::cancelled());
        }
    }
}

/// Opens an Arke Picker modal window inside an already running GPUI `App` (resident Arke or
/// GPUI test context) and invokes `on_done` exactly once with the user's choice or cancel.
pub(crate) fn open(
    services: Services,
    request: PickerRequest,
    persist_last_dir: bool,
    on_done: impl FnOnce(PickerReply) + 'static,
    cx: &mut App,
) -> Option<WindowHandle<PickerView>> {
    let title = default_title(&request);
    let owner_ref = request
        .owner_hwnd
        .filter(|&h| h != 0)
        .map(WindowRef::from_raw);
    let material = SettingsStore::global(cx).read(cx).settings.material;
    let window_background = if theme::mica_available()
        && material != crate::settings::Material::Solid
    {
        match material {
            crate::settings::Material::Acrylic => gpui::WindowBackgroundAppearance::AcrylicBackdrop,
            crate::settings::Material::MicaAlt => gpui::WindowBackgroundAppearance::MicaAltBackdrop,
            crate::settings::Material::Mica | crate::settings::Material::Solid => {
                gpui::WindowBackgroundAppearance::MicaBackdrop
            }
        }
    } else {
        gpui::WindowBackgroundAppearance::Opaque
    };
    let width = theme::scaled_px(1080.);
    let height = theme::scaled_px(700.);
    let min_w = theme::scaled_px(740.);
    let min_h = theme::scaled_px(480.);
    let bounds = Bounds::centered(None, size(width, height), cx);

    let done_cell = Rc::new(RefCell::new(Some(Box::new(on_done) as DoneCallback)));
    let done_for_window = Rc::clone(&done_cell);
    let opened = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some(title.into()),
                appears_transparent: true,
                ..Default::default()
            }),
            window_decorations: Some(crate::chrome::DECORATIONS),
            focus: true,
            app_id: crate::app_windows::window_app_id(),
            window_min_size: Some(size(min_w, min_h)),
            window_background,
            ..Default::default()
        },
        move |window, cx| {
            crate::workspace::apply_theme(window, cx);
            if let Some(child_ref) = window_ref(window) {
                crate::platform::sys::label_app_window(child_ref);
            }
            let cb = done_for_window.borrow_mut().take();
            let view =
                cx.new(|cx| PickerView::new(services, request, persist_last_dir, cb, window, cx));
            // If Windows didn't activate the window on first show, assert foreground + focus once.
            window.on_next_frame(move |window, _| {
                if !window.is_window_active()
                    && let Some(live_ref) = window_ref(window)
                {
                    crate::platform::sys::present_picker_window(live_ref, owner_ref, false);
                }
            });
            view
        },
    );
    match opened {
        Ok(handle) => {
            cx.activate(true);
            let _ = handle.update(cx, |view, window, cx| {
                if let Some(child_ref) = window_ref(window) {
                    crate::platform::sys::present_picker_window(child_ref, owner_ref, true);
                }
                view.focus_initial(window, cx);
            });
            Some(handle)
        }
        Err(err) => {
            log::error!("picker: cannot open picker window: {err:#}");
            if let Some(cb) = done_cell.borrow_mut().take() {
                cb(PickerReply::fallback(format!(
                    "cannot open picker window: {err}"
                )));
            }
            None
        }
    }
}

/// Runs a standalone GPUI application hosting a single Arke Picker modal window and returns its
/// [`PickerReply`] when closed. Used when `--pick-file`, `--pick-folder`, or `--picker-host` runs
/// without a resident Arke already listening.
///
/// Uses lightweight local-only services (skipping remote/SFTP/WebDAV/phone/archive startup) so
/// standalone dialogs open as fast as possible.
pub(crate) fn run_standalone(request: PickerRequest) -> PickerReply {
    crate::crashlog::init();
    crate::text_input::set_edit_labels(crate::cli::edit_label);
    crate::platform::sys::take_taskbar_identity();
    crate::platform::sys::refresh_ui_settings();
    rust_i18n::set_locale(&crate::platform::sys::ui_locale());
    theme::set_mica_available(crate::window_place::use_mica());
    arke_core::fs::mark_ui_thread();

    let (tx, rx) = flume::bounded::<PickerReply>(1);
    let app = gpui_platform::application()
        .with_assets(Assets)
        .with_quit_mode(gpui::QuitMode::Explicit);
    app.run(move |cx: &mut App| {
        crate::platform::sys::sync_ui_settings(cx);
        let _store = SettingsStore::init(crate::settings::default_path(), cx);
        // Bind TextInput editing shortcuts (Backspace, Delete, arrows, Ctrl+A/C/V/X/Z, Enter,
        // Escape) BEFORE picker shortcuts so every input box works identically to main Arke.
        crate::text_input::bind_keys(cx);
        bind_keys(cx);
        let services = Services {
            fs: Arc::new(arke_core::RealFs),
            shell: Arc::new(crate::platform::SystemShell),
            remotes: crate::remote_shell::local_only(),
        };
        let done_tx = tx.clone();
        let opened = open(
            services,
            request,
            true,
            move |reply| {
                let _ = done_tx.send(reply);
            },
            cx,
        );
        if opened.is_none() {
            cx.quit();
            return;
        }
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
    });
    rx.try_recv().unwrap_or_else(|_| PickerReply::cancelled())
}

pub(super) fn default_title(request: &PickerRequest) -> String {
    if let Some(title) = request.title.as_deref().map(str::trim)
        && !title.is_empty()
    {
        return title.to_owned();
    }
    match request.mode {
        PickerMode::OpenFile => {
            if request.multiple {
                "Open Files".to_owned()
            } else {
                "Open File".to_owned()
            }
        }
        PickerMode::OpenFolder => {
            if request.multiple {
                "Select Folders".to_owned()
            } else {
                "Select Folder".to_owned()
            }
        }
        PickerMode::SaveFile => "Save File".to_owned(),
    }
}

pub(super) fn default_ok_label(request: &PickerRequest) -> String {
    if let Some(label) = request.ok_label.as_deref().map(str::trim)
        && !label.is_empty()
    {
        return label.replace('&', "");
    }
    match request.mode {
        PickerMode::OpenFile => "Open".to_owned(),
        PickerMode::OpenFolder => "Select Folder".to_owned(),
        PickerMode::SaveFile => "Save".to_owned(),
    }
}

pub(super) fn default_cancel_label(request: &PickerRequest) -> String {
    if let Some(label) = request.cancel_label.as_deref().map(str::trim)
        && !label.is_empty()
    {
        return label.replace('&', "");
    }
    "Cancel".to_owned()
}

impl PickerView {
    pub(crate) fn new(
        services: Services,
        request: PickerRequest,
        persist_last_dir: bool,
        done: Option<DoneCallback>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let opened_at = Instant::now();
        let active_filter = request.active_filter_zero_based().unwrap_or(0);
        let initial_dir = resolve_initial_dir(&request, persist_last_dir);
        log::info!(
            "picker: opened mode={:?} start={} multiple={} filters={} caller={:?}",
            request.mode,
            initial_dir.display(),
            request.multiple,
            request.filters.len(),
            request.caller_process
        );

        let list_focus = cx.focus_handle();
        let path_input = cx.new(|cx| TextInput::new("Enter path...", cx));
        let filter_input = cx.new(|cx| TextInput::new("Search files or deep search...", cx));
        let name_input = cx.new(|cx| {
            let mut input = TextInput::new("File name", cx);
            if let Some(default_name) = request.default_name.as_deref()
                && !default_name.is_empty()
            {
                input.set_text(default_name, cx);
                select_filename_stem(&mut input, default_name, cx);
            }
            input
        });
        let new_folder_input = cx.new(|cx| TextInput::new("New folder name", cx));

        let (io_tx, io_rx) = flume::unbounded::<IoEvent>();
        let dir_service = DirService::new(
            Arc::clone(&services.fs),
            Arc::new(move |event| {
                let _ = io_tx.send(event);
            }),
        );
        let (search_tx, search_rx) = flume::unbounded::<SearchResults>();
        let search_service = SearchService::with_index(
            Arc::clone(&services.fs),
            Arc::new(move |results| {
                let _ = search_tx.send(results);
            }),
            Some(Arc::new(crate::global_search::indexed_tree)),
        );
        let media = MediaStore::global(&services, cx);

        let settings_store = SettingsStore::global(cx);
        let subscriptions = vec![
            cx.subscribe_in(&path_input, window, Self::on_path_input),
            cx.subscribe_in(&filter_input, window, Self::on_filter_input),
            cx.subscribe_in(&name_input, window, Self::on_name_input),
            cx.subscribe_in(&new_folder_input, window, Self::on_new_folder_input),
            cx.observe(&media, |_, _, cx| cx.notify()),
            cx.observe_in(&settings_store, window, |_, _, window, cx| {
                crate::workspace::apply_theme(window, cx);
                cx.notify();
            }),
        ];

        let (favorites, recents) = read_sidebar_settings(&request, cx);
        let prefs = if persist_last_dir {
            load_picker_prefs()
        } else {
            PickerPrefs::default()
        };
        let sort = prefs.to_sort_spec();
        let view_mode = if request.mode.is_folder() {
            prefs.folder_view_mode
        } else {
            prefs.view_mode
        };
        let preview_open = prefs.preview_open;
        let show_hidden =
            request.show_hidden || SettingsStore::global(cx).read(cx).settings.show_hidden;

        let mut this = Self {
            request,
            services,
            media,
            dir_service,
            search_service,
            current_dir: initial_dir.clone(),
            entries: Arc::new(Vec::new()),
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            generation: Gen::default(),
            loading: true,
            load_error: None,
            status_error: None,
            status_notice: None,
            visible: Vec::new(),
            deep_search: false,
            deep_gen: Gen::default(),
            deep_root: None,
            deep_results: None,
            deep_hits: Vec::new(),
            kind_filter: PickerKindFilter::All,
            cursor: None,
            anchor: None,
            selected: HashSet::new(),
            active_filter,
            filter_menu_open: false,
            sort,
            show_hidden,
            sort_menu_open: false,
            view_mode,
            preview_open,
            editing_path: false,
            creating_folder: false,
            overwrite: None,
            quick_places: Vec::new(),
            drives: Vec::new(),
            favorites,
            recents,
            list_focus,
            scroll: UniformListScrollHandle::new(),
            list_width: Rc::new(Cell::new(px(0.))),
            path_input,
            filter_input,
            name_input,
            new_folder_input,
            _subscriptions: subscriptions,
            done,
            finished: Arc::new(AtomicBool::new(false)),
            persist_last_dir,
            opened_at,
        };

        // Drain DirService IoEvents reactively.
        cx.spawn(async move |entity, cx| {
            while let Ok(event) = io_rx.recv_async().await {
                if entity
                    .update(cx, |this, cx| this.on_io_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        // Drain recursive Deep Search snapshots reactively.
        cx.spawn(async move |entity, cx| {
            while let Ok(results) = search_rx.recv_async().await {
                if entity
                    .update(cx, |this, cx| this.on_search_results(results, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        // Load OS known places & drives on a background thread.
        let shell = Arc::clone(&this.services.shell);
        let places_task = crate::ask::on_thread("picker-places", move || shell.load_places());
        cx.spawn(async move |entity, cx| {
            if let Some(places) = places_task.await {
                let _ = entity.update(cx, |this, cx| {
                    this.merge_sidebar_places(places);
                    cx.notify();
                });
            }
        })
        .detach();

        this.load_dir(initial_dir, PickerNav::Replace, cx);
        this.focus_initial(window, cx);
        this
    }

    /// Merges OS known folders and drives into the sidebar:
    /// - Upgrades matching Favorites with their proper colored OS known-folder icons
    /// - Deduplicates Places against Favorites and Recent against all sections so no folder
    ///   ever appears twice or lights up in two sections simultaneously.
    pub(crate) fn merge_sidebar_places(&mut self, places: Vec<Place>) {
        let (quick, drives) = split_places(places);
        for fav in &mut self.favorites {
            if let Some(matched) = quick
                .iter()
                .chain(&drives)
                .find(|p| arke_core::path::same(&p.path, &fav.path))
            {
                fav.icon = matched.icon;
            }
        }
        self.quick_places = quick
            .into_iter()
            .filter(|q| {
                !self
                    .favorites
                    .iter()
                    .any(|f| arke_core::path::same(&f.path, &q.path))
            })
            .collect();
        self.drives = drives;
        let all_known: Vec<PathBuf> = self
            .favorites
            .iter()
            .chain(&self.quick_places)
            .chain(&self.drives)
            .map(|i| i.path.clone())
            .collect();
        self.recents
            .retain(|r| !all_known.iter().any(|k| arke_core::path::same(k, &r.path)));
    }

    pub(super) fn focus_initial(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.request.mode.is_save() {
            let focus = self.name_input.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        } else {
            window.focus(&self.list_focus, cx);
        }
    }

    /// Navigates to `dir` asynchronously via `DirService`.
    pub(super) fn navigate(&mut self, dir: PathBuf, kind: PickerNav, cx: &mut Context<Self>) {
        self.editing_path = false;
        self.creating_folder = false;
        self.overwrite = None;
        self.status_error = None;
        self.status_notice = None;
        self.filter_menu_open = false;
        self.sort_menu_open = false;
        self.stop_deep_search();
        self.deep_search = false;
        self.kind_filter = PickerKindFilter::All;
        self.filter_input
            .update(cx, |input, cx| input.set_text("", cx));
        self.load_dir(dir, kind, cx);
    }

    /// Clicks a column header or picks a sort column from the Sort menu.
    /// Clicking the active column flips ascending/descending; picking a new column uses its
    /// natural direction (A–Z for Name/Type/Extension, newest/largest first for Dates/Size).
    pub(crate) fn click_sort_column(&mut self, column: SortColumn, cx: &mut Context<Self>) {
        if self.sort.column == column {
            self.sort.ascending = !self.sort.ascending;
        } else {
            self.sort.column = column;
            self.sort.ascending = column.starts_ascending();
        }
        self.apply_sort(cx);
    }

    /// Sets sort direction explicitly (Ascending / Descending) from the Sort menu.
    pub(super) fn set_sort_direction(&mut self, ascending: bool, cx: &mut Context<Self>) {
        if self.sort.ascending != ascending {
            self.sort.ascending = ascending;
            self.apply_sort(cx);
        }
    }

    /// Toggles keeping folders grouped above files regardless of sort direction.
    pub(super) fn toggle_folders_first(&mut self, cx: &mut Context<Self>) {
        self.sort.always_first = !self.sort.always_first;
        self.sort.mixed = false;
        self.apply_sort(cx);
    }

    /// Toggles showing hidden files in the picker and reloads the current folder (and deep search).
    pub(super) fn toggle_show_hidden(&mut self, cx: &mut Context<Self>) {
        self.show_hidden = !self.show_hidden;
        self.sort_menu_open = false;
        let dir = self.current_dir.clone();
        self.load_dir(dir, PickerNav::Replace, cx);
        if self.deep_search {
            self.trigger_deep_search(cx);
        }
    }

    /// Short display label for the currently active sort column.
    pub(super) const fn sort_label(&self) -> &'static str {
        match self.sort.column {
            SortColumn::Name => "Name",
            SortColumn::Modified => "Modified",
            SortColumn::Type => "Type",
            SortColumn::Size => "Size",
            SortColumn::Created => "Created",
            SortColumn::Extension => "Extension",
            SortColumn::Attributes
            | SortColumn::Dimensions
            | SortColumn::Length
            | SortColumn::Bitrate => "Name",
        }
    }

    /// Switches between Details view and visual Thumbnail Grid view.
    pub(crate) fn set_view_mode(&mut self, mode: PickerViewMode, cx: &mut Context<Self>) {
        if self.view_mode != mode {
            self.view_mode = mode;
            self.save_prefs();
            cx.notify();
        }
    }

    /// Toggles the right-hand Live Preview glass island.
    pub(crate) fn toggle_preview(&mut self, cx: &mut Context<Self>) {
        self.preview_open = !self.preview_open;
        self.save_prefs();
        cx.notify();
    }

    /// Focuses the search/filter input and selects any existing query so typing immediately
    /// replaces it.
    pub(super) fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sort_menu_open = false;
        self.filter_menu_open = false;
        self.filter_input
            .update(cx, |input, cx| input.select_all_text(cx));
        let focus = self.filter_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Toggles recursive subfolder Deep Search (`Ctrl+K` or Deep chip) and focuses the search box.
    pub(super) fn toggle_deep_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_deep_search(!self.deep_search, cx);
        self.focus_filter(window, cx);
    }

    /// Enables or disables recursive subfolder Deep Search.
    pub(crate) fn set_deep_search(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.deep_search == on {
            return;
        }
        self.deep_search = on;
        self.status_error = None;
        self.status_notice = None;
        if on {
            self.trigger_deep_search(cx);
        } else {
            self.stop_deep_search();
            self.rebuild_visible(cx);
        }
        cx.notify();
    }

    /// Updates the quick kind filter chip (`All`, `Folders`, `Images`, `Videos`, `Docs`, `Code`...).
    pub(crate) fn set_kind_filter(&mut self, kind: PickerKindFilter, cx: &mut Context<Self>) {
        if self.kind_filter == kind {
            return;
        }
        self.kind_filter = kind;
        if self.is_deep_active(cx) {
            self.rebuild_deep_hits(cx);
        } else {
            self.rebuild_visible(cx);
        }
        cx.notify();
    }

    /// Whether recursive Deep Search is currently displaying subfolder results (Deep mode is on
    /// and the search box has a non-empty query).
    pub(super) fn is_deep_active(&self, cx: &App) -> bool {
        self.deep_search && !self.filter_input.read(cx).text().trim().is_empty()
    }

    /// Whether Deep Search is actively scanning folders in the background.
    pub(super) fn is_deep_scanning(&self, cx: &App) -> bool {
        self.is_deep_active(cx) && self.deep_results.as_ref().is_none_or(|r| r.searching)
    }

    fn stop_deep_search(&mut self) {
        self.search_service.stop();
        self.deep_root = None;
        self.deep_results = None;
        self.deep_hits.clear();
    }

    fn trigger_deep_search(&mut self, cx: &mut Context<Self>) {
        let raw = self.filter_input.read(cx).text().trim().to_owned();
        if raw.is_empty() {
            self.deep_results = None;
            self.deep_hits.clear();
            self.rebuild_visible(cx);
            cx.notify();
            return;
        }
        let clock = crate::platform::sys::clock();
        let mut query = arke_core::index_query::Query::parse(&raw, clock);
        query.names = arke_core::index_query::NameMatch::Similar;
        let root = self.current_dir.clone();
        let key = (root.clone(), self.show_hidden);
        let listing = (!self.loading).then(|| Arc::clone(&self.entries));
        if self.deep_root.as_ref() == Some(&key) {
            self.deep_gen = self.search_service.set_listed(query, listing);
        } else {
            self.deep_gen =
                self.search_service
                    .start_listed(root, self.show_hidden, query, listing);
            self.deep_root = Some(key);
        }
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        cx.notify();
    }

    fn on_search_results(&mut self, results: SearchResults, cx: &mut Context<Self>) {
        if !self.deep_search || results.generation != self.deep_gen {
            return;
        }
        self.deep_results = Some(results);
        self.rebuild_deep_hits(cx);
        cx.notify();
    }

    fn rebuild_deep_hits(&mut self, _cx: &App) {
        let Some(results) = &self.deep_results else {
            self.deep_hits.clear();
            self.cursor = None;
            self.anchor = None;
            self.selected.clear();
            return;
        };
        let filter = self.request.filters.get(self.active_filter);
        let folder_only = self.request.mode.is_folder();
        let kind_filter = self.kind_filter;

        let prev_rel = self
            .cursor
            .and_then(|vis| self.deep_hits.get(vis))
            .map(|h| Arc::clone(&h.rel));

        let mut next: Vec<Arc<SearchHit>> = Vec::with_capacity(results.hits.len());
        for hit in results.hits.iter() {
            let entry = &hit.entry;
            if folder_only && !entry.is_dir_like() {
                continue;
            }
            if !entry.is_dir_like()
                && let Some(filter) = filter
                && !filter.matches_file_name(&entry.name)
            {
                continue;
            }
            if !kind_filter.matches(entry) {
                continue;
            }
            next.push(Arc::clone(hit));
        }

        let next_cursor = prev_rel
            .and_then(|rel| next.iter().position(|h| h.rel == rel))
            .or_else(|| (!next.is_empty()).then_some(0));

        self.deep_hits = next;
        self.cursor = next_cursor;
        self.selected.clear();
        if let Some(c) = next_cursor {
            self.selected.insert(c);
            self.anchor = Some(c);
        } else {
            self.anchor = None;
        }
    }

    /// Total number of currently displayed items (Deep Search hits or filtered current folder).
    pub(super) fn item_count(&self, cx: &App) -> usize {
        if self.is_deep_active(cx) {
            self.deep_hits.len()
        } else {
            self.visible.len()
        }
    }

    /// Computes responsive, ruler-straight grid metrics `(cols, tile_w, gap, side_pad)` from the
    /// live-measured list container width. Every tile receives an explicit fixed pixel width
    /// (`tile_w`) with `.flex_none()` so long unbroken folder names never stretch a column.
    pub(crate) fn grid_metrics(&self) -> (usize, Pixels, Pixels, Pixels) {
        let gap = theme::s_8();
        let min_pad = theme::s_12();
        let raw_w = self.list_width.get();
        let avail = if raw_w > px(120.) {
            raw_w
        } else if self.preview_open {
            theme::scaled_px(568.)
        } else {
            theme::scaled_px(832.)
        };
        let inner = (avail - min_pad * 2.).max(theme::scaled_px(320.));
        let target = theme::scaled_px(114.);
        let cols = (((f32::from(inner) + f32::from(gap)) / (f32::from(target) + f32::from(gap)))
            .floor() as usize)
            .clamp(3, 8);
        let tile_w = px(
            ((f32::from(inner) - f32::from(gap) * (cols.saturating_sub(1)) as f32) / cols as f32)
                .floor()
                .max(96.),
        );
        let used = tile_w * cols as f32 + gap * (cols.saturating_sub(1)) as f32;
        let side_pad = ((avail - used) / 2.).floor().max(min_pad);
        (cols, tile_w, gap, side_pad)
    }

    /// Responsive column count for Grid view derived from [`Self::grid_metrics`].
    pub(super) fn grid_cols(&self) -> usize {
        self.grid_metrics().0
    }

    /// Number of virtualized rows rendered by `uniform_list` (1 item per row in Details,
    /// `self.grid_cols()` tiles per row in Grid).
    pub(super) fn list_row_count(&self, cx: &App) -> usize {
        let count = self.item_count(cx);
        let cols = self.grid_cols();
        match self.view_mode {
            PickerViewMode::Details => count,
            PickerViewMode::Grid => count.div_ceil(cols),
        }
    }

    /// Maps an item index to its virtualized row index in `uniform_list`.
    pub(super) fn scroll_row_for(&self, vis_ix: usize) -> usize {
        match self.view_mode {
            PickerViewMode::Details => vis_ix,
            PickerViewMode::Grid => vis_ix / self.grid_cols(),
        }
    }

    /// Human-readable name of the folder(s) that clicking Select Folder will confirm.
    pub(super) fn selected_folder_target_label(&self, cx: &App) -> String {
        let dirs: Vec<PathBuf> = self
            .sorted_selected_items(cx)
            .into_iter()
            .filter(|(is_dir, _)| *is_dir)
            .map(|(_, path)| path)
            .collect();
        if dirs.is_empty() {
            leaf_label(&self.current_dir)
        } else if dirs.len() == 1 || !self.request.multiple {
            leaf_label(&dirs[0])
        } else {
            format!("{} folders selected", dirs.len())
        }
    }

    /// Returns a unified view of item `vis_ix` regardless of whether normal folder browsing or
    /// recursive Deep Search is active.
    pub(super) fn item_at(&self, vis_ix: usize, cx: &App) -> Option<PickerItem<'_>> {
        if self.is_deep_active(cx) {
            let hit = self.deep_hits.get(vis_ix)?;
            let root = self
                .deep_results
                .as_ref()
                .map_or(self.current_dir.as_path(), |r| r.root.as_path());
            let full_path = root.join(&*hit.rel);
            let parent_dir = full_path
                .parent()
                .map_or_else(|| root.to_path_buf(), Path::to_path_buf);
            let rel_path = Path::new(&*hit.rel);
            let rel_dir = rel_path
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty());
            Some(PickerItem {
                entry: &hit.entry,
                full_path,
                parent_dir,
                rel_dir,
                snippet: hit.snippet.as_deref(),
            })
        } else {
            let entry = self.entry_at(vis_ix)?;
            Some(PickerItem {
                entry,
                full_path: self.current_dir.join(&*entry.name),
                parent_dir: self.current_dir.clone(),
                rel_dir: None,
                snippet: None,
            })
        }
    }

    /// Copies the currently selected path(s) (or current directory path) to the system clipboard.
    pub(super) fn copy_selected_paths(&mut self, cx: &mut Context<Self>) {
        let mut indices: Vec<usize> = self.selected.iter().copied().collect();
        indices.sort_unstable();
        let mut paths: Vec<String> = indices
            .into_iter()
            .filter_map(|ix| {
                self.item_at(ix, cx)
                    .map(|item| item.full_path.display().to_string())
            })
            .collect();
        if paths.is_empty() {
            paths.push(self.current_dir.display().to_string());
        }
        let count = paths.len();
        let joined = paths.join("\n");
        cx.write_to_clipboard(ClipboardItem::new_string(joined));
        self.status_error = None;
        self.status_notice = Some(if count == 1 {
            "Copied path to clipboard".to_owned()
        } else {
            format!("Copied {count} paths to clipboard")
        });
        cx.notify();
    }

    fn save_prefs(&self) {
        if !self.persist_last_dir {
            return;
        }
        let is_folder = self.request.mode.is_folder();
        let sort = self.sort;
        let view_mode = self.view_mode;
        let preview_open = self.preview_open;
        let _ = std::thread::Builder::new()
            .name("picker-prefs".to_owned())
            .spawn(move || {
                let mut prefs = load_picker_prefs();
                prefs.column = sort.column;
                prefs.ascending = sort.ascending;
                prefs.always_first = sort.always_first;
                if is_folder {
                    prefs.folder_view_mode = view_mode;
                } else {
                    prefs.view_mode = view_mode;
                }
                prefs.preview_open = preview_open;
                save_picker_prefs(&prefs);
            });
    }

    fn apply_sort(&mut self, cx: &mut Context<Self>) {
        let spec = self.sort;
        self.save_prefs();
        if let Some(sorted) = arke_core::service::resort_at_once(&self.entries, spec) {
            self.entries = Arc::new(sorted);
            self.rebuild_visible(cx);
            cx.notify();
        } else {
            let entries = Arc::clone(&self.entries);
            let generation = self.generation;
            let task = crate::ask::on_thread("picker-sort", move || {
                arke_core::service::resort(&entries, spec)
            });
            cx.spawn(async move |entity, cx| {
                if let Some(sorted) = task.await {
                    let _ = entity.update(cx, |this, cx| {
                        if this.generation == generation && this.sort == spec {
                            this.entries = Arc::new(sorted);
                            this.rebuild_visible(cx);
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }
    }

    fn load_dir(&mut self, dir: PathBuf, kind: PickerNav, cx: &mut Context<Self>) {
        match kind {
            PickerNav::Push if self.current_dir != dir => {
                self.back_stack.push(self.current_dir.clone());
                self.forward_stack.clear();
            }
            PickerNav::Push | PickerNav::Replace | PickerNav::Back | PickerNav::Forward => {}
        }
        self.current_dir.clone_from(&dir);
        self.loading = true;
        self.load_error = None;
        self.entries = Arc::new(Vec::new());
        self.visible.clear();
        self.cursor = None;
        self.anchor = None;
        self.selected.clear();
        self.generation = self.dir_service.navigate(
            dir,
            ListOptions {
                sort: self.sort,
                show_hidden: self.show_hidden,
                watch: false,
                follow_shortcut: true,
            },
        );
        cx.notify();
    }

    fn on_io_event(&mut self, event: IoEvent, cx: &mut Context<Self>) {
        match event {
            IoEvent::Listing {
                generation,
                path,
                entries,
                complete,
                ..
            } if generation == self.generation => {
                self.current_dir = path;
                self.entries = entries;
                self.loading = !complete;
                if !self.is_deep_active(cx) {
                    self.rebuild_visible(cx);
                }
                cx.notify();
            }
            IoEvent::ListFailed {
                generation, error, ..
            } if generation == self.generation => {
                self.loading = false;
                self.load_error = Some(error);
                self.entries = Arc::new(Vec::new());
                self.visible.clear();
                cx.notify();
            }
            IoEvent::IsFile { generation, path } if generation == self.generation => {
                if let Some(parent) = path.parent() {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    if self.request.mode.is_save() && !name.is_empty() {
                        self.name_input.update(cx, |input, cx| {
                            input.set_text(&name, cx);
                            select_filename_stem(input, &name, cx);
                        });
                    }
                    self.load_dir(parent.to_path_buf(), PickerNav::Replace, cx);
                }
            }
            _ => {}
        }
    }

    /// Recomputes `self.visible` from `self.entries` using the active file filter, quick kind
    /// pill, and smart live query (`ext:`, `type:`, `>size`, `<size`, `-exclude`, multi-term).
    pub(super) fn rebuild_visible(&mut self, cx: &App) {
        let query = self.filter_input.read(cx).text().trim().to_owned();
        let filter = self.request.filters.get(self.active_filter);
        let folder_only = self.request.mode.is_folder();
        let kind_filter = self.kind_filter;

        let prev_name = self
            .cursor
            .and_then(|vis| self.visible.get(vis).copied())
            .and_then(|ix| self.entries.get(ix))
            .map(|e| Arc::clone(&e.name));

        let mut next = Vec::with_capacity(self.entries.len());
        for (ix, entry) in self.entries.iter().enumerate() {
            if folder_only && !entry.is_dir_like() {
                continue;
            }
            if !entry.is_dir_like()
                && let Some(filter) = filter
                && !filter.matches_file_name(&entry.name)
            {
                continue;
            }
            if !kind_filter.matches(entry) {
                continue;
            }
            if !query.is_empty() && !matches_smart_query(entry, &query) {
                continue;
            }
            next.push(ix);
        }

        let next_cursor = prev_name
            .and_then(|name| next.iter().position(|&ix| self.entries[ix].name == name))
            .or_else(|| (!next.is_empty()).then_some(0));

        self.visible = next;
        self.cursor = next_cursor;
        self.selected.clear();
        if let Some(c) = next_cursor {
            self.selected.insert(c);
            self.anchor = Some(c);
        } else {
            self.anchor = None;
        }
    }

    pub(super) fn entry_at(&self, vis_ix: usize) -> Option<&Entry> {
        let model_ix = *self.visible.get(vis_ix)?;
        self.entries.get(model_ix)
    }

    pub(super) fn select_single(&mut self, vis_ix: usize, cx: &mut Context<Self>) {
        if vis_ix >= self.item_count(cx) {
            return;
        }
        self.cursor = Some(vis_ix);
        self.anchor = Some(vis_ix);
        self.selected.clear();
        self.selected.insert(vis_ix);
        self.overwrite = None;
        self.status_error = None;
        self.status_notice = None;
        self.scroll
            .scroll_to_item(self.scroll_row_for(vis_ix), ScrollStrategy::Nearest);
        if self.request.mode.is_save()
            && let Some(item) = self.item_at(vis_ix, cx)
            && !item.entry.is_dir_like()
        {
            let name = item.entry.name.to_string();
            self.name_input
                .update(cx, |input, cx| input.set_text(&name, cx));
        }
        cx.notify();
    }

    pub(super) fn toggle_select(&mut self, vis_ix: usize, cx: &mut Context<Self>) {
        if !self.request.multiple {
            self.select_single(vis_ix, cx);
            return;
        }
        if vis_ix >= self.item_count(cx) {
            return;
        }
        self.cursor = Some(vis_ix);
        self.anchor = Some(vis_ix);
        if !self.selected.remove(&vis_ix) {
            self.selected.insert(vis_ix);
        }
        self.status_notice = None;
        self.scroll
            .scroll_to_item(self.scroll_row_for(vis_ix), ScrollStrategy::Nearest);
        cx.notify();
    }

    pub(super) fn extend_select(&mut self, vis_ix: usize, cx: &mut Context<Self>) {
        if !self.request.multiple {
            self.select_single(vis_ix, cx);
            return;
        }
        if vis_ix >= self.item_count(cx) {
            return;
        }
        let anchor = self.anchor.unwrap_or(vis_ix);
        let (lo, hi) = if anchor <= vis_ix {
            (anchor, vis_ix)
        } else {
            (vis_ix, anchor)
        };
        self.selected.clear();
        for ix in lo..=hi {
            self.selected.insert(ix);
        }
        self.cursor = Some(vis_ix);
        self.status_notice = None;
        self.scroll
            .scroll_to_item(self.scroll_row_for(vis_ix), ScrollStrategy::Nearest);
        cx.notify();
    }

    pub(super) fn move_cursor(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        let len = self.item_count(cx);
        if len == 0 {
            return;
        }
        let next = match self.cursor {
            Some(cur) => cur.saturating_add_signed(delta).min(len - 1),
            None => 0,
        };
        if extend {
            self.extend_select(next, cx);
        } else {
            self.select_single(next, cx);
        }
    }

    pub(super) fn activate_row(
        &mut self,
        vis_ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((is_dir, full_path, parent_dir, name)) = self.item_at(vis_ix, cx).map(|item| {
            (
                item.entry.is_dir_like(),
                item.full_path,
                item.parent_dir,
                item.entry.name.to_string(),
            )
        }) else {
            return;
        };
        if is_dir {
            self.navigate(full_path, PickerNav::Push, cx);
            window.focus(&self.list_focus, cx);
        } else if self.request.mode.is_save() {
            if parent_dir != self.current_dir {
                self.navigate(parent_dir, PickerNav::Push, cx);
            }
            self.name_input
                .update(cx, |input, cx| input.set_text(&name, cx));
            self.confirm(window, cx);
        } else {
            self.select_single(vis_ix, cx);
            self.confirm(window, cx);
        }
    }

    /// Confirms the current selection (Open / Select Folder / Save).
    pub(super) fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.status_error = None;
        self.status_notice = None;
        match self.request.mode {
            PickerMode::OpenFolder => self.confirm_folder(window, cx),
            PickerMode::OpenFile => self.confirm_open_file(window, cx),
            PickerMode::SaveFile => self.confirm_save_file(false, window, cx),
        }
    }

    fn confirm_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut chosen: Vec<PathBuf> = self
            .sorted_selected_items(cx)
            .into_iter()
            .filter(|(is_dir, _)| *is_dir)
            .map(|(_, path)| path)
            .collect();
        if chosen.is_empty() {
            chosen.push(self.current_dir.clone());
        } else if !self.request.multiple {
            chosen.truncate(1);
        }
        let folder = chosen
            .first()
            .cloned()
            .unwrap_or_else(|| self.current_dir.clone());
        self.finish(
            PickerReply::chosen(chosen, Some(folder), self.active_filter + 1),
            window,
            cx,
        );
    }

    fn confirm_open_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.sorted_selected_items(cx);
        if selected.len() == 1 && selected[0].0 {
            let folder = selected[0].1.clone();
            self.navigate(folder, PickerNav::Push, cx);
            return;
        }
        let mut files: Vec<PathBuf> = selected
            .into_iter()
            .filter(|(is_dir, _)| !*is_dir)
            .map(|(_, path)| path)
            .collect();
        if files.is_empty() {
            self.status_error = Some("Select a file to open.".to_owned());
            cx.notify();
            return;
        }
        if !self.request.multiple {
            files.truncate(1);
        }
        let folder = files
            .first()
            .and_then(|p| p.parent())
            .map_or_else(|| self.current_dir.clone(), Path::to_path_buf);
        self.finish(
            PickerReply::chosen(files, Some(folder), self.active_filter + 1),
            window,
            cx,
        );
    }

    pub(super) fn confirm_save_file(
        &mut self,
        overwrite_confirmed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let raw = self.name_input.read(cx).text().trim().to_owned();
        if raw.is_empty() {
            self.status_error = Some("Enter a file name.".to_owned());
            let focus = self.name_input.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
            cx.notify();
            return;
        }
        let filter_1based = self.active_filter + 1;
        let resolved_name = self.request.resolve_save_name(&raw, filter_1based);
        if resolved_name.is_empty() || has_invalid_filename_chars(&resolved_name) {
            self.status_error = Some("File name contains invalid characters.".to_owned());
            cx.notify();
            return;
        }
        let target = self.current_dir.join(&resolved_name);
        let exists_in_listing = self
            .entries
            .iter()
            .any(|e| e.name.eq_ignore_ascii_case(&resolved_name));
        if self.request.overwrite_prompt && !overwrite_confirmed && exists_in_listing {
            self.overwrite = Some(OverwritePrompt {
                name: resolved_name,
            });
            cx.notify();
            return;
        }
        self.finish(
            PickerReply::chosen(vec![target], Some(self.current_dir.clone()), filter_1based),
            window,
            cx,
        );
    }

    pub(super) fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finish(PickerReply::cancelled(), window, cx);
    }

    fn finish(&mut self, reply: PickerReply, window: &mut Window, cx: &mut Context<Self>) {
        if self.finished.swap(true, Ordering::AcqRel) {
            return;
        }
        self.search_service.stop();
        if reply.ok && self.persist_last_dir {
            let key = self.request.memory_key();
            let dir = reply
                .folder
                .clone()
                .unwrap_or_else(|| self.current_dir.clone());
            let _ = std::thread::Builder::new()
                .name("picker-remember".to_owned())
                .spawn(move || save_last_dir(&key, &dir));
        }
        log::info!(
            "picker: finished ok={} cancelled={} paths={} filter_index={} in {} ms",
            reply.ok,
            reply.cancelled,
            reply.paths.len(),
            reply.filter_index,
            self.opened_at.elapsed().as_millis()
        );
        if let Some(done) = self.done.take() {
            done(reply);
        }
        window.remove_window();
        cx.notify();
    }

    fn sorted_selected_items(&self, cx: &App) -> Vec<(bool, PathBuf)> {
        let mut indices: Vec<usize> = self.selected.iter().copied().collect();
        indices.sort_unstable();
        indices
            .into_iter()
            .filter_map(|vis| {
                self.item_at(vis, cx)
                    .map(|item| (item.entry.is_dir_like(), item.full_path))
            })
            .collect()
    }

    pub(super) fn go_up(&mut self, cx: &mut Context<Self>) {
        if let Some(parent) = self.current_dir.parent()
            && parent != self.current_dir.as_path()
        {
            self.navigate(parent.to_path_buf(), PickerNav::Push, cx);
        }
    }

    pub(super) fn go_back(&mut self, cx: &mut Context<Self>) {
        if let Some(prev) = self.back_stack.pop() {
            self.forward_stack.push(self.current_dir.clone());
            self.navigate(prev, PickerNav::Back, cx);
        }
    }

    pub(super) fn go_forward(&mut self, cx: &mut Context<Self>) {
        if let Some(next) = self.forward_stack.pop() {
            self.back_stack.push(self.current_dir.clone());
            self.navigate(next, PickerNav::Forward, cx);
        }
    }

    pub(super) fn refresh(&mut self, cx: &mut Context<Self>) {
        let dir = self.current_dir.clone();
        self.load_dir(dir, PickerNav::Replace, cx);
        if self.is_deep_active(cx) {
            self.deep_root = None;
            self.trigger_deep_search(cx);
        }
    }

    pub(super) fn start_edit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_path = true;
        self.sort_menu_open = false;
        self.filter_menu_open = false;
        let current = self.current_dir.display().to_string();
        self.path_input.update(cx, |input, cx| {
            input.set_text(&current, cx);
            input.select_all_text(cx);
        });
        let focus = self.path_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(super) fn start_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.creating_folder = true;
        self.overwrite = None;
        self.status_error = None;
        self.status_notice = None;
        self.sort_menu_open = false;
        self.filter_menu_open = false;
        self.new_folder_input.update(cx, |input, cx| {
            input.set_text("New Folder", cx);
            input.select_all_text(cx);
        });
        let focus = self.new_folder_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(super) fn submit_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.new_folder_input.read(cx).text().trim().to_owned();
        if name.is_empty() || has_invalid_filename_chars(&name) {
            self.status_error = Some("Enter a valid folder name.".to_owned());
            cx.notify();
            return;
        }
        let parent = self.current_dir.clone();
        let target = parent.join(&name);
        let shell = Arc::clone(&self.services.shell);
        let owner = window_ref(window);
        let op = FileOp::NewFolder { parent, name };
        self.creating_folder = false;
        window.focus(&self.list_focus, cx);
        let task = crate::ask::on_thread("picker-new-folder", move || shell.file_op(&op, owner));
        cx.spawn(async move |entity, cx| {
            let outcome = task.await;
            let _ = entity.update(cx, |this, cx| match outcome {
                Some(Ok(_)) => {
                    this.navigate(target, PickerNav::Push, cx);
                }
                Some(Err(err)) => {
                    this.status_error = Some(format!("Could not create folder: {err}"));
                    cx.notify();
                }
                None => {}
            });
        })
        .detach();
    }

    pub(super) fn pick_filter(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.request.filters.len() {
            self.active_filter = index;
            self.filter_menu_open = false;
            if self.is_deep_active(cx) {
                self.rebuild_deep_hits(cx);
            } else {
                self.rebuild_visible(cx);
            }
            cx.notify();
        }
    }

    fn on_path_input(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Confirm => {
                let raw = self.path_input.read(cx).text().trim().to_owned();
                self.editing_path = false;
                if !raw.is_empty() {
                    let trimmed = raw.trim_matches('"');
                    self.navigate(PathBuf::from(trimmed), PickerNav::Push, cx);
                }
                window.focus(&self.list_focus, cx);
                cx.notify();
            }
            InputEvent::Cancel => {
                self.editing_path = false;
                window.focus(&self.list_focus, cx);
                cx.notify();
            }
            InputEvent::Changed => {}
        }
    }

    fn on_filter_input(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Changed => {
                self.status_notice = None;
                if self.deep_search {
                    self.trigger_deep_search(cx);
                } else {
                    self.rebuild_visible(cx);
                    cx.notify();
                }
            }
            InputEvent::Confirm => {
                window.focus(&self.list_focus, cx);
                if let Some(cur) = self.cursor {
                    self.activate_row(cur, window, cx);
                } else if !self.deep_search && !self.filter_input.read(cx).text().trim().is_empty()
                {
                    // Zero matches in current folder + Enter -> automatically escalate to Deep Search!
                    self.set_deep_search(true, cx);
                }
            }
            InputEvent::Cancel => {
                if !self.filter_input.read(cx).text().is_empty() {
                    self.filter_input
                        .update(cx, |input, cx| input.set_text("", cx));
                    self.stop_deep_search();
                    self.rebuild_visible(cx);
                } else if self.deep_search {
                    self.deep_search = false;
                    self.stop_deep_search();
                    self.rebuild_visible(cx);
                }
                window.focus(&self.list_focus, cx);
                cx.notify();
            }
        }
    }

    fn on_name_input(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Confirm => self.confirm_save_file(false, window, cx),
            InputEvent::Cancel => self.cancel(window, cx),
            InputEvent::Changed => {
                self.overwrite = None;
                self.status_error = None;
                self.status_notice = None;
                cx.notify();
            }
        }
    }

    fn on_new_folder_input(
        &mut self,
        _: &Entity<TextInput>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Confirm => self.submit_new_folder(window, cx),
            InputEvent::Cancel => {
                self.creating_folder = false;
                window.focus(&self.list_focus, cx);
                cx.notify();
            }
            InputEvent::Changed => {}
        }
    }

    /// Breadcrumb segments for `self.current_dir` (`(label, full_path)`).
    pub(super) fn breadcrumbs(&self) -> Vec<(String, PathBuf)> {
        let mut out: Vec<(String, PathBuf)> = Vec::new();
        let mut acc = PathBuf::new();
        for comp in self.current_dir.components() {
            acc.push(comp.as_os_str());
            let label = match comp {
                std::path::Component::Prefix(p) => p.as_os_str().to_string_lossy().into_owned(),
                std::path::Component::RootDir => {
                    if let Some((last, path)) = out.last_mut() {
                        *path = acc.clone();
                        if !last.ends_with('\\') && !last.ends_with('/') {
                            last.push(std::path::MAIN_SEPARATOR);
                        }
                        continue;
                    }
                    "/".to_owned()
                }
                _ => comp.as_os_str().to_string_lossy().into_owned(),
            };
            out.push((label, acc.clone()));
        }
        out
    }

    /// Handles printable keys while the file list has focus for instant type-to-filter search.
    /// Calls `cx.stop_propagation()` so Windows `WM_CHAR` does not double-insert the first letter.
    pub(super) fn handle_type_to_filter(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.control
            || event.keystroke.modifiers.alt
            || event.keystroke.modifiers.platform
        {
            return;
        }
        let Some(text) = event.keystroke.key_char.as_deref() else {
            return;
        };
        if text.is_empty() || text.chars().all(char::is_control) {
            return;
        }
        // Ignore a bare Spacebar press when the search box is empty (e.g. toggling preview/scroll).
        if text.trim().is_empty() && self.filter_input.read(cx).text().is_empty() {
            return;
        }
        if !self.list_focus.is_focused(window) {
            return;
        }
        let next = format!("{}{text}", self.filter_input.read(cx).text());
        self.filter_input
            .update(cx, |input, cx| input.replace_text(&next, cx));
        let focus = self.filter_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        if self.deep_search {
            self.trigger_deep_search(cx);
        } else {
            self.rebuild_visible(cx);
            cx.notify();
        }
        cx.stop_propagation();
    }
}

#[cfg(test)]
impl PickerView {
    pub(crate) const fn is_loading(&self) -> bool {
        self.loading
    }

    pub(crate) fn is_deep_searching(&self, cx: &App) -> bool {
        self.is_deep_scanning(cx)
    }

    pub(crate) fn visible_names(&self, cx: &App) -> Vec<String> {
        if self.is_deep_active(cx) {
            self.deep_hits
                .iter()
                .map(|h| h.entry.name.to_string())
                .collect()
        } else {
            self.visible
                .iter()
                .filter_map(|&ix| self.entries.get(ix))
                .map(|e| e.name.to_string())
                .collect()
        }
    }

    pub(crate) fn overwrite_name(&self) -> Option<String> {
        self.overwrite.as_ref().map(|o| o.name.clone())
    }

    pub(crate) fn submit_save_confirmation(
        &mut self,
        overwrite_confirmed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.confirm_save_file(overwrite_confirmed, window, cx);
    }

    pub(crate) const fn sort_spec(&self) -> SortSpec {
        self.sort
    }

    pub(crate) const fn view_mode(&self) -> PickerViewMode {
        self.view_mode
    }

    pub(crate) const fn preview_open(&self) -> bool {
        self.preview_open
    }

    pub(crate) fn set_filter_query(&mut self, query: &str, cx: &mut Context<Self>) {
        self.filter_input
            .update(cx, |input, cx| input.set_text(query, cx));
        if self.deep_search {
            self.trigger_deep_search(cx);
        } else {
            self.rebuild_visible(cx);
            cx.notify();
        }
    }

    pub(crate) fn filter_input_entity(&self) -> Entity<TextInput> {
        self.filter_input.clone()
    }

    pub(crate) fn path_input_entity(&self) -> Entity<TextInput> {
        self.path_input.clone()
    }

    pub(crate) fn is_editing_path(&self) -> bool {
        self.editing_path
    }
}

/// Selects only the filename stem (before the last `.ext`) in Save mode so typing replaces the
/// name immediately while preserving the default extension.
fn select_filename_stem(input: &mut TextInput, name: &str, cx: &mut Context<TextInput>) {
    let stem_end = name.rfind('.').filter(|&dot| dot > 0).unwrap_or(name.len());
    input.select_range(0..stem_end, cx);
}

/// Smart local query matcher supporting:
/// - Multi-term AND (`report 2026`)
/// - Negated exclusions (`-temp`, `!old`)
/// - Extension tokens (`ext:pdf`, `*.png`, `.mp4`)
/// - Kind tokens (`type:image|video|audio|doc|code|archive|folder`)
/// - Size thresholds (`>10mb`, `<500kb`)
/// - Fuzzy subsequence fallback for each positive name term
fn matches_smart_query(entry: &Entry, raw_query: &str) -> bool {
    let lower_name = entry.name.to_lowercase();
    let lower_ext = entry.extension().to_lowercase();
    for raw_tok in raw_query.split_whitespace() {
        let tok = raw_tok.to_lowercase();
        if let Some(neg) = tok
            .strip_prefix('-')
            .or_else(|| tok.strip_prefix('!'))
            .filter(|s| !s.is_empty())
        {
            if lower_name.contains(neg) {
                return false;
            }
            continue;
        }
        if let Some(ext) = tok
            .strip_prefix("ext:")
            .or_else(|| tok.strip_prefix("*."))
            .or_else(|| {
                tok.starts_with('.')
                    .then(|| tok.trim_start_matches('.'))
                    .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric()))
            })
        {
            let wanted = ext.trim_start_matches('.');
            if entry.is_dir_like() || lower_ext != wanted {
                return false;
            }
            continue;
        }
        if let Some(kind) = tok
            .strip_prefix("type:")
            .or_else(|| tok.strip_prefix("kind:"))
        {
            let matched = match kind {
                "folder" | "folders" | "dir" => PickerKindFilter::Folders.matches(entry),
                "image" | "images" | "img" | "photo" => PickerKindFilter::Images.matches(entry),
                "video" | "videos" | "vid" => PickerKindFilter::Videos.matches(entry),
                "audio" | "music" => PickerKindFilter::Audio.matches(entry),
                "doc" | "docs" | "document" | "pdf" => PickerKindFilter::Documents.matches(entry),
                "code" | "src" | "text" => PickerKindFilter::Code.matches(entry),
                "archive" | "zip" => PickerKindFilter::Archives.matches(entry),
                _ => true,
            };
            if !matched {
                return false;
            }
            continue;
        }
        if let Some(min_sz) = tok.strip_prefix('>').and_then(parse_size_bytes) {
            if entry.is_dir_like() || entry.size <= min_sz {
                return false;
            }
            continue;
        }
        if let Some(max_sz) = tok.strip_prefix('<').and_then(parse_size_bytes) {
            if entry.is_dir_like() || entry.size >= max_sz {
                return false;
            }
            continue;
        }
        if !matches_query_term(&lower_name, &tok) {
            return false;
        }
    }
    true
}

fn parse_size_bytes(spec: &str) -> Option<u64> {
    let s = spec.trim();
    if s.is_empty() {
        return None;
    }
    let split = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let num: f64 = s[..split].parse().ok()?;
    let mult: f64 = match s[split..].trim() {
        "" | "b" => 1.0,
        "k" | "kb" => 1024.0,
        "m" | "mb" => 1024.0 * 1024.0,
        "g" | "gb" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((num * mult).max(0.0) as u64)
}

fn matches_query_term(lower_name: &str, query_lower: &str) -> bool {
    if lower_name.contains(query_lower) {
        return true;
    }
    let mut chars = lower_name.chars();
    for q in query_lower.chars() {
        if !chars.any(|c| c == q) {
            return false;
        }
    }
    true
}

fn has_invalid_filename_chars(name: &str) -> bool {
    matches!(name, "." | "..")
        || name
            .chars()
            .any(|c| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c < ' ')
}

fn read_sidebar_settings(
    request: &PickerRequest,
    cx: &mut App,
) -> (Vec<SidebarItem>, Vec<SidebarItem>) {
    let mut favorites = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for custom in &request.custom_places {
        if seen.insert(custom.clone()) {
            favorites.push(SidebarItem {
                label: leaf_label(custom),
                path: custom.clone(),
                icon: Icon::Folder,
            });
        }
    }
    let store_entity = SettingsStore::global(cx);
    let store = store_entity.read(cx);
    if let Some(favs) = &store.settings.favorites {
        for path in favs {
            if seen.insert(path.clone()) {
                favorites.push(SidebarItem {
                    label: leaf_label(path),
                    path: path.clone(),
                    icon: Icon::Folder,
                });
            }
        }
    }
    let mut recents = Vec::new();
    let mut seen_recent: HashSet<PathBuf> = HashSet::new();
    for path in &store.state.get().recent {
        if seen.contains(path) || !seen_recent.insert(path.clone()) {
            continue;
        }
        recents.push(SidebarItem {
            label: leaf_label(path),
            path: path.clone(),
            icon: Icon::Folder,
        });
        if recents.len() >= 4 {
            break;
        }
    }
    (favorites, recents)
}

fn split_places(places: Vec<Place>) -> (Vec<SidebarItem>, Vec<SidebarItem>) {
    let mut folders = Vec::new();
    let mut drives = Vec::new();
    for place in places {
        let (icon, is_drive) = match place.kind {
            PlaceKind::Drive { remote: true, .. } => (Icon::NetDrive, true),
            PlaceKind::Drive { remote: false, .. } => (Icon::Drive, true),
            PlaceKind::Cloud => (Icon::Cloud, false),
            PlaceKind::Folder(KnownFolder::Profile) => (Icon::KfUser, false),
            PlaceKind::Folder(KnownFolder::Desktop) => (Icon::KfDesktop, false),
            PlaceKind::Folder(KnownFolder::Downloads) => (Icon::KfDownload, false),
            PlaceKind::Folder(KnownFolder::Documents) => (Icon::KfDocuments, false),
            PlaceKind::Folder(KnownFolder::Pictures) => (Icon::KfPictures, false),
            PlaceKind::Folder(KnownFolder::Music) => (Icon::KfMusic, false),
            PlaceKind::Folder(KnownFolder::Videos) => (Icon::KfVideos, false),
            PlaceKind::Wsl | PlaceKind::Phone => (Icon::Folder, true),
        };
        let item = SidebarItem {
            label: place.label,
            path: place.path,
            icon,
        };
        if is_drive {
            drives.push(item);
        } else {
            folders.push(item);
        }
    }
    (folders, drives)
}

fn leaf_label(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| path.display().to_string())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PickerPrefs {
    #[serde(default)]
    column: SortColumn,
    #[serde(default = "default_true")]
    ascending: bool,
    #[serde(default = "default_true")]
    always_first: bool,
    #[serde(default)]
    view_mode: PickerViewMode,
    #[serde(default = "default_grid")]
    folder_view_mode: PickerViewMode,
    #[serde(default)]
    preview_open: bool,
}

const fn default_true() -> bool {
    true
}

const fn default_grid() -> PickerViewMode {
    PickerViewMode::Grid
}

impl Default for PickerPrefs {
    fn default() -> Self {
        Self {
            column: SortColumn::Name,
            ascending: true,
            always_first: true,
            view_mode: PickerViewMode::Details,
            folder_view_mode: PickerViewMode::Grid,
            preview_open: false,
        }
    }
}

impl PickerPrefs {
    fn to_sort_spec(&self) -> SortSpec {
        SortSpec {
            column: self.column,
            ascending: self.ascending,
            always_first: self.always_first,
            ..SortSpec::default()
        }
    }
}

fn prefs_path() -> Option<PathBuf> {
    crate::paths::local_dir().map(|dir| dir.join(PICKER_PREFS_FILE))
}

fn load_picker_prefs() -> PickerPrefs {
    let Some(path) = prefs_path() else {
        return PickerPrefs::default();
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_picker_prefs(prefs: &PickerPrefs) {
    let Some(path) = prefs_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string_pretty(prefs) {
        let _ = std::fs::write(path, json);
    }
}

fn resolve_initial_dir(request: &PickerRequest, persist_last_dir: bool) -> PathBuf {
    if let Some(start) = &request.start_dir
        && (!persist_last_dir || start.is_dir())
    {
        return start.clone();
    }
    if persist_last_dir
        && let Some(saved) = load_last_dir(&request.memory_key())
        && saved.is_dir()
    {
        return saved;
    }
    if let Some(default_dir) = &request.default_dir
        && (!persist_last_dir || default_dir.is_dir())
    {
        return default_dir.clone();
    }
    if let Some(start) = &request.start_dir {
        return start.clone();
    }
    crate::app_windows::home_folder()
}

fn last_dirs_path() -> Option<PathBuf> {
    crate::paths::local_dir().map(|dir| dir.join(LAST_DIRS_FILE))
}

fn load_last_dir(key: &str) -> Option<PathBuf> {
    let path = last_dirs_path()?;
    let text = std::fs::read_to_string(path).ok()?;
    let map: BTreeMap<String, PathBuf> = serde_json::from_str(&text).ok()?;
    map.get(key).cloned()
}

fn save_last_dir(key: &str, dir: &Path) {
    let Some(path) = last_dirs_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut map: BTreeMap<String, PathBuf> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    map.insert(key.to_owned(), dir.to_path_buf());
    if let Ok(json) = serde_json::to_string_pretty(&map) {
        let _ = std::fs::write(path, json);
    }
}
