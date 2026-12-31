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

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use arke_core::dialog_shim::{LAST_DIRS_FILE, PickerMode, PickerReply, PickerRequest};
use arke_core::{DirService, Entry, Gen, IoEvent, ListOptions, SortColumn, SortSpec};
use gpui::{
    App, AppContext as _, Bounds, Context, Entity, FocusHandle, Focusable, KeyBinding,
    ScrollStrategy, Subscription, TitlebarOptions, UniformListScrollHandle, Window, WindowBounds,
    WindowHandle, WindowOptions, actions, size,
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
        PickerNewFolder,
        PickerSelectAll,
        PickerTogglePreview,
        PickerConfirm,
        PickerCancel,
    ]
);

const CONTEXT: &str = "ArkePicker";
const PAGE_STEP: usize = 12;
pub(super) const GRID_COLS: usize = 4;

/// Registers keyboard shortcuts for the Arke Picker modal window.
pub(crate) fn bind_keys(cx: &mut App) {
    let ctx = Some(CONTEXT);
    cx.bind_keys([
        KeyBinding::new("up", PickerMoveUp, ctx),
        KeyBinding::new("down", PickerMoveDown, ctx),
        KeyBinding::new("left", PickerMoveLeft, ctx),
        KeyBinding::new("shift-up", PickerExtendUp, ctx),
        KeyBinding::new("shift-down", PickerExtendDown, ctx),
        KeyBinding::new("home", PickerMoveHome, ctx),
        KeyBinding::new("end", PickerMoveEnd, ctx),
        KeyBinding::new("pageup", PickerPageUp, ctx),
        KeyBinding::new("pagedown", PickerPageDown, ctx),
        KeyBinding::new("enter", PickerEnter, ctx),
        KeyBinding::new("ctrl-enter", PickerConfirm, ctx),
        KeyBinding::new("right", PickerOpenSelectedFolder, ctx),
        KeyBinding::new("backspace", PickerGoUp, ctx),
        KeyBinding::new("alt-up", PickerGoUp, ctx),
        KeyBinding::new("alt-left", PickerBack, ctx),
        KeyBinding::new("alt-right", PickerForward, ctx),
        KeyBinding::new("f5", PickerRefresh, ctx),
        KeyBinding::new("ctrl-l", PickerEditPath, ctx),
        KeyBinding::new("alt-d", PickerEditPath, ctx),
        KeyBinding::new("ctrl-f", PickerFocusFilter, ctx),
        KeyBinding::new("ctrl-shift-n", PickerNewFolder, ctx),
        KeyBinding::new("ctrl-a", PickerSelectAll, ctx),
        KeyBinding::new("alt-p", PickerTogglePreview, ctx),
        KeyBinding::new("escape", PickerCancel, ctx),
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
    pub(super) current_dir: PathBuf,
    pub(super) entries: Arc<Vec<Entry>>,
    pub(super) back_stack: Vec<PathBuf>,
    pub(super) forward_stack: Vec<PathBuf>,
    pub(super) generation: Gen,
    pub(super) loading: bool,
    pub(super) load_error: Option<String>,
    pub(super) status_error: Option<String>,
    /// Filtered indices into `self.entries` matching search query + active file filter.
    pub(super) visible: Vec<usize>,
    /// Cursor index into `self.visible`.
    pub(super) cursor: Option<usize>,
    /// Anchor index into `self.visible` for Shift-range selection.
    pub(super) anchor: Option<usize>,
    /// Selected indices into `self.visible`.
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
    bind_keys(cx);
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
    let width = theme::scaled_px(1040.);
    let height = theme::scaled_px(680.);
    let min_w = theme::scaled_px(720.);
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
                crate::platform::sys::present_picker_window(child_ref, owner_ref, true);
                window.on_next_frame(move |window, _| {
                    if let Some(live_ref) = window_ref(window) {
                        crate::platform::sys::present_picker_window(live_ref, owner_ref, false);
                    }
                });
            }
            let cb = done_for_window.borrow_mut().take();
            cx.new(|cx| PickerView::new(services, request, persist_last_dir, cb, window, cx))
        },
    );
    match opened {
        Ok(handle) => {
            cx.activate(true);
            let _ = handle.update(cx, |_, window, _| {
                if let Some(child_ref) = window_ref(window) {
                    crate::platform::sys::present_picker_window(child_ref, owner_ref, true);
                }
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
        let filter_input = cx.new(|cx| TextInput::new("Type to filter...", cx));
        let name_input = cx.new(|cx| {
            let mut input = TextInput::new("File name", cx);
            if let Some(default_name) = request.default_name.as_deref()
                && !default_name.is_empty()
            {
                input.set_text(default_name, cx);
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
        let view_mode = prefs.view_mode;
        let preview_open = prefs.preview_open;
        let show_hidden =
            request.show_hidden || SettingsStore::global(cx).read(cx).settings.show_hidden;

        let mut this = Self {
            request,
            services,
            media,
            dir_service,
            current_dir: initial_dir.clone(),
            entries: Arc::new(Vec::new()),
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
            generation: Gen::default(),
            loading: true,
            load_error: None,
            status_error: None,
            visible: Vec::new(),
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

        // Load OS known places & drives on a background thread.
        let shell = Arc::clone(&this.services.shell);
        let places_task = crate::ask::on_thread("picker-places", move || shell.load_places());
        cx.spawn(async move |entity, cx| {
            if let Some(places) = places_task.await {
                let _ = entity.update(cx, |this, cx| {
                    let (quick, drives) = split_places(places);
                    this.quick_places = quick;
                    this.drives = drives;
                    // Deduplicate recents against newly arrived quick places / drives so the
                    // sidebar stays calm and uncluttered.
                    let known: HashSet<&Path> = this
                        .favorites
                        .iter()
                        .chain(&this.quick_places)
                        .chain(&this.drives)
                        .map(|i| i.path.as_path())
                        .collect();
                    let deduped: Vec<SidebarItem> = this
                        .recents
                        .iter()
                        .filter(|r| !known.contains(r.path.as_path()))
                        .cloned()
                        .collect();
                    this.recents = deduped;
                    cx.notify();
                });
            }
        })
        .detach();

        this.load_dir(initial_dir, PickerNav::Replace, cx);

        if this.request.mode.is_save() {
            let focus = this.name_input.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
        } else {
            window.focus(&this.list_focus, cx);
        }
        this
    }

    /// Navigates to `dir` asynchronously via `DirService`.
    pub(super) fn navigate(&mut self, dir: PathBuf, kind: PickerNav, cx: &mut Context<Self>) {
        self.editing_path = false;
        self.creating_folder = false;
        self.overwrite = None;
        self.status_error = None;
        self.filter_menu_open = false;
        self.sort_menu_open = false;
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

    /// Toggles showing hidden files in the picker and reloads the current folder.
    pub(super) fn toggle_show_hidden(&mut self, cx: &mut Context<Self>) {
        self.show_hidden = !self.show_hidden;
        self.sort_menu_open = false;
        let dir = self.current_dir.clone();
        self.load_dir(dir, PickerNav::Replace, cx);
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

    /// Number of virtualized rows rendered by `uniform_list` (1 item per row in Details,
    /// `GRID_COLS` tiles per row in Grid).
    pub(super) const fn list_row_count(&self) -> usize {
        match self.view_mode {
            PickerViewMode::Details => self.visible.len(),
            PickerViewMode::Grid => self.visible.len().div_ceil(GRID_COLS),
        }
    }

    /// Maps an item index in `self.visible` to its virtualized row index in `uniform_list`.
    pub(super) const fn scroll_row_for(&self, vis_ix: usize) -> usize {
        match self.view_mode {
            PickerViewMode::Details => vis_ix,
            PickerViewMode::Grid => vis_ix / GRID_COLS,
        }
    }

    fn save_prefs(&self) {
        if !self.persist_last_dir {
            return;
        }
        let prefs = PickerPrefs::from_view(self);
        let _ = std::thread::Builder::new()
            .name("picker-prefs".to_owned())
            .spawn(move || save_picker_prefs(&prefs));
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
                self.rebuild_visible(cx);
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
                        self.name_input
                            .update(cx, |input, cx| input.set_text(&name, cx));
                    }
                    self.load_dir(parent.to_path_buf(), PickerNav::Replace, cx);
                }
            }
            _ => {}
        }
    }

    /// Recomputes `self.visible` from `self.entries` using the active file filter and live query.
    pub(super) fn rebuild_visible(&mut self, cx: &App) {
        let query = self.filter_input.read(cx).text().trim().to_lowercase();
        let filter = self.request.filters.get(self.active_filter);
        let folder_only = self.request.mode.is_folder();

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
            if !query.is_empty() && !matches_query(&entry.name, &query) {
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
        if vis_ix >= self.visible.len() {
            return;
        }
        self.cursor = Some(vis_ix);
        self.anchor = Some(vis_ix);
        self.selected.clear();
        self.selected.insert(vis_ix);
        self.overwrite = None;
        self.status_error = None;
        self.scroll
            .scroll_to_item(self.scroll_row_for(vis_ix), ScrollStrategy::Nearest);
        if self.request.mode.is_save()
            && let Some(entry) = self.entry_at(vis_ix)
            && !entry.is_dir_like()
        {
            let name = entry.name.to_string();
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
        if vis_ix >= self.visible.len() {
            return;
        }
        self.cursor = Some(vis_ix);
        self.anchor = Some(vis_ix);
        if !self.selected.remove(&vis_ix) {
            self.selected.insert(vis_ix);
        }
        self.scroll
            .scroll_to_item(self.scroll_row_for(vis_ix), ScrollStrategy::Nearest);
        cx.notify();
    }

    pub(super) fn extend_select(&mut self, vis_ix: usize, cx: &mut Context<Self>) {
        if !self.request.multiple {
            self.select_single(vis_ix, cx);
            return;
        }
        if vis_ix >= self.visible.len() {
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
        self.scroll
            .scroll_to_item(self.scroll_row_for(vis_ix), ScrollStrategy::Nearest);
        cx.notify();
    }

    pub(super) fn move_cursor(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        let len = self.visible.len();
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
        let Some(entry) = self.entry_at(vis_ix).cloned() else {
            return;
        };
        let path = self.current_dir.join(&*entry.name);
        if entry.is_dir_like() {
            self.navigate(path, PickerNav::Push, cx);
            window.focus(&self.list_focus, cx);
        } else {
            self.select_single(vis_ix, cx);
            self.confirm(window, cx);
        }
    }

    /// Confirms the current selection (Open / Select Folder / Save).
    pub(super) fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.status_error = None;
        match self.request.mode {
            PickerMode::OpenFolder => self.confirm_folder(window, cx),
            PickerMode::OpenFile => self.confirm_open_file(window, cx),
            PickerMode::SaveFile => self.confirm_save_file(false, window, cx),
        }
    }

    fn confirm_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut chosen: Vec<PathBuf> = self
            .sorted_selected_entries()
            .into_iter()
            .filter(|e| e.is_dir_like())
            .map(|e| self.current_dir.join(&*e.name))
            .collect();
        if chosen.is_empty() {
            chosen.push(self.current_dir.clone());
        } else if !self.request.multiple {
            chosen.truncate(1);
        }
        self.finish(
            PickerReply::chosen(
                chosen,
                Some(self.current_dir.clone()),
                self.active_filter + 1,
            ),
            window,
            cx,
        );
    }

    fn confirm_open_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.sorted_selected_entries();
        if selected.len() == 1 && selected[0].is_dir_like() {
            let folder = self.current_dir.join(&*selected[0].name);
            self.navigate(folder, PickerNav::Push, cx);
            return;
        }
        let mut files: Vec<PathBuf> = selected
            .into_iter()
            .filter(|e| !e.is_dir_like())
            .map(|e| self.current_dir.join(&*e.name))
            .collect();
        if files.is_empty() {
            self.status_error = Some("Select a file to open.".to_owned());
            cx.notify();
            return;
        }
        if !self.request.multiple {
            files.truncate(1);
        }
        self.finish(
            PickerReply::chosen(
                files,
                Some(self.current_dir.clone()),
                self.active_filter + 1,
            ),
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

    fn sorted_selected_entries(&self) -> Vec<&Entry> {
        let mut indices: Vec<usize> = self.selected.iter().copied().collect();
        indices.sort_unstable();
        indices
            .into_iter()
            .filter_map(|vis| self.entry_at(vis))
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
    }

    pub(super) fn start_edit_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing_path = true;
        let current = self.current_dir.display().to_string();
        self.path_input
            .update(cx, |input, cx| input.set_text(&current, cx));
        let focus = self.path_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    pub(super) fn start_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.creating_folder = true;
        self.overwrite = None;
        self.status_error = None;
        self.new_folder_input
            .update(cx, |input, cx| input.set_text("New Folder", cx));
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
            self.rebuild_visible(cx);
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
                    self.navigate(PathBuf::from(&raw), PickerNav::Push, cx);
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
                self.rebuild_visible(cx);
                cx.notify();
            }
            InputEvent::Confirm => {
                window.focus(&self.list_focus, cx);
                if let Some(cur) = self.cursor {
                    self.activate_row(cur, window, cx);
                }
            }
            InputEvent::Cancel => {
                if !self.filter_input.read(cx).text().is_empty() {
                    self.filter_input
                        .update(cx, |input, cx| input.set_text("", cx));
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
        if !self.list_focus.is_focused(window) {
            return;
        }
        let next = format!("{}{text}", self.filter_input.read(cx).text());
        self.filter_input
            .update(cx, |input, cx| input.set_text(&next, cx));
        let focus = self.filter_input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.rebuild_visible(cx);
        cx.notify();
    }
}

#[cfg(test)]
impl PickerView {
    pub(crate) const fn is_loading(&self) -> bool {
        self.loading
    }

    pub(crate) fn visible_names(&self) -> Vec<String> {
        self.visible
            .iter()
            .filter_map(|&ix| self.entries.get(ix))
            .map(|e| e.name.to_string())
            .collect()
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
        self.rebuild_visible(cx);
        cx.notify();
    }
}

fn matches_query(name: &str, query_lower: &str) -> bool {
    let lower = name.to_lowercase();
    if lower.contains(query_lower) {
        return true;
    }
    let mut chars = lower.chars();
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
    #[serde(default)]
    preview_open: bool,
}

const fn default_true() -> bool {
    true
}

impl Default for PickerPrefs {
    fn default() -> Self {
        Self {
            column: SortColumn::Name,
            ascending: true,
            always_first: true,
            view_mode: PickerViewMode::Details,
            preview_open: false,
        }
    }
}

impl PickerPrefs {
    const fn from_view(view: &PickerView) -> Self {
        Self {
            column: view.sort.column,
            ascending: view.sort.ascending,
            always_first: view.sort.always_first,
            view_mode: view.view_mode,
            preview_open: view.preview_open,
        }
    }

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
