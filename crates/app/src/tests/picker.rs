// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! End-to-end GPUI tests for the Arke Picker modal window and the `"cmd": "pick"` integration API.

use std::cell::RefCell;
use std::rc::Rc;

use arke_core::dialog_shim::{PickerFilter, PickerMode, PickerReply, PickerRequest};
use serde_json::Value;

use super::*;
use crate::api::{self, Action, Probe, Snapshot, Target};
use crate::picker::{
    PickerCancel, PickerConfirm, PickerEnter, PickerMoveDown, PickerSelectAll, PickerView,
};

fn picker_fs() -> Arc<FakeFs> {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\work",
        vec![
            dir("sub"),
            file("alpha.txt", 10),
            file("beta.txt", 20),
            file("notes.md", 30),
            file("photo.png", 40),
        ],
    );
    fs.insert_dir(Path::new(r"C:\work").join("sub"), vec![file("deep.txt", 5)]);
    fs.insert_dir(r"C:\empty", vec![]);
    fs
}

fn setup_picker<'a>(
    cx: &'a mut TestAppContext,
    fs: Arc<FakeFs>,
    request: PickerRequest,
) -> (
    Entity<PickerView>,
    Rc<RefCell<Option<PickerReply>>>,
    &'a mut VisualTestContext,
) {
    arke_core::fs::mark_ui_thread();
    rust_i18n::set_locale("en");
    crate::text_input::set_edit_labels(crate::cli::edit_label);
    cx.executor().allow_parking();
    cx.update(|cx| {
        crate::text_input::bind_keys(cx);
        crate::picker::bind_keys(cx);
    });
    let reply_slot: Rc<RefCell<Option<PickerReply>>> = Rc::new(RefCell::new(None));
    let capture = Rc::clone(&reply_slot);
    let services = Services {
        fs,
        shell: Arc::new(FakeShell::default()),
        remotes: crate::remote_shell::test_remotes(),
    };
    let (view, vcx) = cx.add_window_view(move |window, cx| {
        PickerView::new(
            services,
            request,
            false,
            Some(Box::new(move |reply| {
                *capture.borrow_mut() = Some(reply);
            })),
            window,
            cx,
        )
    });
    wait(vcx, "picker listing loaded", |cx| {
        !view.read_with(cx, |this, _| this.is_loading())
    });
    (view, reply_slot, vcx)
}

#[gpui::test]
fn open_file_filters_and_confirms_selection(cx: &mut TestAppContext) {
    let req = PickerRequest {
        mode: PickerMode::OpenFile,
        start_dir: Some(PathBuf::from(r"C:\work")),
        filters: vec![
            PickerFilter::from_pair("Documents", "*.md;*.txt"),
            PickerFilter::from_pair("All files", "*.*"),
        ],
        ..PickerRequest::default()
    };
    let (view, reply_slot, vcx) = setup_picker(cx, picker_fs(), req);

    let names = view.read_with(vcx, |this, cx| this.visible_names(cx));
    assert!(names.contains(&"sub".to_owned()), "folders stay visible");
    assert!(names.contains(&"alpha.txt".to_owned()));
    assert!(names.contains(&"notes.md".to_owned()));
    assert!(
        !names.contains(&"photo.png".to_owned()),
        "non-matching files are filtered out: {names:?}"
    );

    // Folders sort first (index 0 = "sub"), so move down to "alpha.txt" and press Enter.
    vcx.dispatch_action(PickerMoveDown);
    vcx.dispatch_action(PickerEnter);
    vcx.run_until_parked();

    let reply = reply_slot
        .borrow()
        .clone()
        .expect("confirm produces a PickerReply");
    assert!(reply.ok);
    assert!(!reply.cancelled);
    assert_eq!(reply.filter_index, 1);
    assert_eq!(reply.paths, vec![Path::new(r"C:\work").join("alpha.txt")]);
}

#[gpui::test]
fn open_folder_cancel_and_confirm(cx: &mut TestAppContext) {
    // 1. Cancel with Esc returns cancelled reply.
    let req = PickerRequest {
        mode: PickerMode::OpenFolder,
        start_dir: Some(PathBuf::from(r"C:\work")),
        ..PickerRequest::default()
    };
    let (view, reply_slot, vcx) = setup_picker(cx, picker_fs(), req);
    assert_eq!(
        view.read_with(vcx, |this, _| this.view_mode()),
        crate::picker::PickerViewMode::Grid,
        "folder picking should default to visual Grid view"
    );

    vcx.dispatch_action(PickerCancel);
    vcx.run_until_parked();

    let reply = reply_slot
        .borrow()
        .clone()
        .expect("cancel produces a PickerReply");
    assert!(!reply.ok);
    assert!(reply.cancelled);
    assert!(reply.paths.is_empty());

    // 2. Confirm in an empty folder picks the current folder itself.
    let req2 = PickerRequest {
        mode: PickerMode::OpenFolder,
        start_dir: Some(PathBuf::from(r"C:\empty")),
        ..PickerRequest::default()
    };
    let (_view2, reply_slot2, vcx2) = setup_picker(cx, picker_fs(), req2);

    vcx2.dispatch_action(PickerConfirm);
    vcx2.run_until_parked();

    let reply2 = reply_slot2
        .borrow()
        .clone()
        .expect("confirm produces a PickerReply");
    assert!(reply2.ok);
    assert_eq!(reply2.paths, vec![PathBuf::from(r"C:\empty")]);
}

#[gpui::test]
fn multiselect_select_all_returns_all_matching_files(cx: &mut TestAppContext) {
    let req = PickerRequest {
        mode: PickerMode::OpenFile,
        start_dir: Some(PathBuf::from(r"C:\work")),
        multiple: true,
        filters: vec![PickerFilter::from_pair("Text", "*.txt")],
        ..PickerRequest::default()
    };
    let (_view, reply_slot, vcx) = setup_picker(cx, picker_fs(), req);

    vcx.dispatch_action(PickerSelectAll);
    vcx.dispatch_action(PickerConfirm);
    vcx.run_until_parked();

    let reply = reply_slot
        .borrow()
        .clone()
        .expect("multi-select confirm produces reply");
    assert!(reply.ok);
    assert_eq!(
        reply.paths,
        vec![
            Path::new(r"C:\work").join("alpha.txt"),
            Path::new(r"C:\work").join("beta.txt"),
        ]
    );
}

#[gpui::test]
fn save_mode_appends_extension_and_prompts_before_overwrite(cx: &mut TestAppContext) {
    // 1. Non-existent filename appends active filter extension automatically.
    let req = PickerRequest {
        mode: PickerMode::SaveFile,
        start_dir: Some(PathBuf::from(r"C:\work")),
        default_name: Some("report".to_owned()),
        default_extension: Some("md".to_owned()),
        filters: vec![PickerFilter::from_pair("Markdown", "*.md")],
        ..PickerRequest::default()
    };
    let (view, reply_slot, vcx) = setup_picker(cx, picker_fs(), req);

    view.update_in(vcx, |this, window, cx| {
        this.submit_save_confirmation(false, window, cx);
    });
    vcx.run_until_parked();

    let reply = reply_slot
        .borrow()
        .clone()
        .expect("save returns appended path");
    assert!(reply.ok);
    assert_eq!(reply.paths, vec![Path::new(r"C:\work").join("report.md")]);

    // 2. Existing filename triggers inline overwrite confirmation first.
    let req2 = PickerRequest {
        mode: PickerMode::SaveFile,
        start_dir: Some(PathBuf::from(r"C:\work")),
        default_name: Some("notes".to_owned()),
        default_extension: Some("md".to_owned()),
        overwrite_prompt: true,
        filters: vec![PickerFilter::from_pair("Markdown", "*.md")],
        ..PickerRequest::default()
    };
    let (view2, reply_slot2, vcx2) = setup_picker(cx, picker_fs(), req2);

    view2.update_in(vcx2, |this, window, cx| {
        this.submit_save_confirmation(false, window, cx);
    });
    vcx2.run_until_parked();

    assert!(
        reply_slot2.borrow().is_none(),
        "must not complete before overwrite is confirmed"
    );
    assert_eq!(
        view2
            .read_with(vcx2, |this, _| this.overwrite_name())
            .as_deref(),
        Some("notes.md")
    );

    view2.update_in(vcx2, |this, window, cx| {
        this.submit_save_confirmation(true, window, cx);
    });
    vcx2.run_until_parked();

    let reply2 = reply_slot2
        .borrow()
        .clone()
        .expect("confirmed overwrite completes save");
    assert!(reply2.ok);
    assert_eq!(reply2.paths, vec![Path::new(r"C:\work").join("notes.md")]);
}

#[gpui::test]
fn live_filter_narrows_visible_entries(cx: &mut TestAppContext) {
    let req = PickerRequest {
        mode: PickerMode::OpenFile,
        start_dir: Some(PathBuf::from(r"C:\work")),
        ..PickerRequest::default()
    };
    let (view, _reply_slot, vcx) = setup_picker(cx, picker_fs(), req);

    view.update(vcx, |this, cx| this.set_filter_query("not", cx));
    vcx.run_until_parked();

    assert_eq!(
        view.read_with(vcx, |this, cx| this.visible_names(cx)),
        vec!["notes.md".to_owned()]
    );
}

#[gpui::test]
fn sorting_reorders_entries_by_size_and_name(cx: &mut TestAppContext) {
    let req = PickerRequest {
        mode: PickerMode::OpenFile,
        start_dir: Some(PathBuf::from(r"C:\work")),
        ..PickerRequest::default()
    };
    let (view, _reply_slot, vcx) = setup_picker(cx, picker_fs(), req);

    // Default: Name ascending with folders first.
    assert_eq!(
        view.read_with(vcx, |this, cx| this.visible_names(cx)),
        vec!["sub", "alpha.txt", "beta.txt", "notes.md", "photo.png"]
    );

    // Click Size: starts descending (largest first), keeping folders first.
    view.update(vcx, |this, cx| {
        this.click_sort_column(SortColumn::Size, cx);
    });
    vcx.run_until_parked();
    let spec = view.read_with(vcx, |this, _| this.sort_spec());
    assert_eq!(spec.column, SortColumn::Size);
    assert!(!spec.ascending);
    assert_eq!(
        view.read_with(vcx, |this, cx| this.visible_names(cx)),
        vec!["sub", "photo.png", "notes.md", "beta.txt", "alpha.txt"]
    );

    // Click Size again: flips to ascending (smallest first).
    view.update(vcx, |this, cx| {
        this.click_sort_column(SortColumn::Size, cx);
    });
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |this, _| this.sort_spec().ascending));
    assert_eq!(
        view.read_with(vcx, |this, cx| this.visible_names(cx)),
        vec!["sub", "alpha.txt", "beta.txt", "notes.md", "photo.png"]
    );

    // Click Name twice: first switches to Name A-Z, second flips to Z-A.
    view.update(vcx, |this, cx| {
        this.click_sort_column(SortColumn::Name, cx);
        this.click_sort_column(SortColumn::Name, cx);
    });
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |this, cx| this.visible_names(cx)),
        vec!["sub", "photo.png", "notes.md", "beta.txt", "alpha.txt"]
    );
}

#[gpui::test]
fn grid_view_and_preview_toggle_preserve_selection_and_confirm(cx: &mut TestAppContext) {
    let req = PickerRequest {
        mode: PickerMode::OpenFile,
        start_dir: Some(PathBuf::from(r"C:\work")),
        ..PickerRequest::default()
    };
    let (view, reply_slot, vcx) = setup_picker(cx, picker_fs(), req);

    // Switch to Grid view and toggle preview pane on.
    view.update(vcx, |this, cx| {
        this.set_view_mode(crate::picker::PickerViewMode::Grid, cx);
        this.toggle_preview(cx);
    });
    vcx.run_until_parked();

    assert_eq!(
        view.read_with(vcx, |this, _| this.view_mode()),
        crate::picker::PickerViewMode::Grid
    );
    assert!(view.read_with(vcx, |this, _| this.preview_open()));

    // In 4-column Grid view, MoveDown jumps one visual row (index 0 "sub" -> index 4 "photo.png").
    vcx.dispatch_action(PickerMoveDown);
    vcx.dispatch_action(PickerEnter);
    vcx.run_until_parked();

    let reply = reply_slot
        .borrow()
        .clone()
        .expect("grid confirm produces reply");
    assert!(reply.ok);
    assert_eq!(reply.paths, vec![Path::new(r"C:\work").join("photo.png")]);
}

#[test]
fn apply_smooth_preset_writes_and_reloads_exact_smooth_settings() {
    let dir = std::env::temp_dir().join(format!(
        "arke-smooth-preset-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("settings.json");

    crate::settings::apply_smooth_preset(&path).unwrap();
    let loaded = crate::settings::load(&path).expect("settings reload cleanly");
    assert_eq!(loaded.theme, crate::settings::ThemeMode::System);
    assert_eq!(loaded.accent, crate::settings::Accent::Windows);
    assert_eq!(loaded.material, crate::settings::Material::Acrylic);
    assert_eq!(loaded.tint, crate::settings::Tint::Accent);
    assert_eq!(loaded.dark_shade, crate::settings::DarkShade::Black);
    assert!(loaded.font.is_empty());
    assert_eq!(loaded.font_weight, 600);
    assert_eq!(loaded.ui_scale, 100);

    let _ = std::fs::remove_dir_all(&dir);
}

struct DummyApiEnv;

impl api::Env for DummyApiEnv {
    fn snapshot(&self) -> Snapshot {
        Snapshot::default()
    }

    fn probe(&self, _: &Path) -> Probe {
        Probe::Missing
    }

    fn search(&self, _: &api::Search) -> Result<api::Found, api::ApiError> {
        Err(api::ApiError::new(api::ErrorCode::Unavailable, "no index"))
    }
}

#[test]
fn integration_api_pick_parses_and_rejects_wm_copydata() {
    let req_json = br#"{"v":1,"cmd":"pick","mode":"folder","start":"C:\\work","multiple":true,"filters":["Docs|*.md;*.txt"]}"#;

    // WM_COPYDATA (Target::Window) must be rejected without blocking the UI thread.
    let copydata = api::answer(req_json, Target::Window(42), &DummyApiEnv);
    let reply: Value = serde_json::from_slice(&copydata.reply).unwrap();
    assert_eq!(reply["error"]["code"], "unavailable");
    assert!(copydata.action.is_none());

    // Pipe / `--api` (Target::LastUsed) produces Action::Pick with parsed fields.
    let pipe = api::answer(req_json, Target::LastUsed, &DummyApiEnv);
    match pipe.action {
        Some(Action::Pick { request, .. }) => {
            assert_eq!(request.mode, PickerMode::OpenFolder);
            assert_eq!(request.start_dir, Some(PathBuf::from(r"C:\work")));
            assert!(request.multiple);
            assert_eq!(request.filters.len(), 1);
            assert_eq!(request.filters[0].name, "Docs");
        }
        other => panic!("expected Action::Pick, got {other:?}"),
    }
}

#[gpui::test]
fn smooth_wheel_scroll_interpolates_without_panicking(cx: &mut TestAppContext) {
    use gpui::{
        AnyWindowHandle, AppContext as _, Context, InteractiveElement as _, IntoElement,
        ParentElement, Render, ScrollDelta, ScrollEvent, ScrollHandle, StatefulInteractiveElement,
        Styled, Window, div, point, px,
    };

    struct SmoothWheelGuard;
    impl Drop for SmoothWheelGuard {
        fn drop(&mut self) {
            gpui::set_smooth_wheel_scroll(false);
        }
    }

    struct ScrollBox {
        scroll_handle: ScrollHandle,
    }

    impl Render for ScrollBox {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                div()
                    .id("smooth-scroll-box")
                    .w(px(200.))
                    .h(px(100.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    .child(div().w_full().h(px(1000.))),
            )
        }
    }

    gpui::set_smooth_wheel_scroll(true);
    let _guard = SmoothWheelGuard;

    let scroll_handle = ScrollHandle::new();
    let window: AnyWindowHandle = cx
        .add_window({
            let scroll_handle = scroll_handle.clone();
            move |_, _| ScrollBox { scroll_handle }
        })
        .into();

    cx.update_window(window, |_, window, cx| {
        window.draw(cx).clear(cx);
        // Discrete mouse-wheel notch outside render() must never panic or drop input callbacks.
        window.dispatch_event(
            gpui::PlatformInput::Scroll(ScrollEvent {
                position: point(px(50.), px(50.)),
                delta: ScrollDelta::Lines(point(0., -3.)),
                ..ScrollEvent::default()
            }),
            cx,
        );
    })
    .unwrap();

    let mut prev_y = f32::from(scroll_handle.offset().y);
    let mut frames = 0;
    loop {
        let ran = cx
            .update_window(window, |_, window, cx| {
                let count = window.simulate_next_frame(cx);
                window.draw(cx).clear(cx);
                count
            })
            .unwrap();
        if ran == 0 {
            break;
        }
        frames += 1;
        let cur_y = f32::from(scroll_handle.offset().y);
        assert!(
            cur_y <= prev_y + 0.01,
            "critically damped spring must move monotonically without overshoot: prev={prev_y} cur={cur_y}"
        );
        prev_y = cur_y;
        assert!(frames < 200, "smooth wheel scroll did not settle cleanly");
    }

    assert!(
        frames >= 2,
        "expected multi-frame smooth interpolation, got {frames} frame(s)"
    );
    let settled_y = f32::from(scroll_handle.offset().y);
    assert!(
        settled_y < -20.0,
        "expected scroll offset to advance downward, got {settled_y}"
    );

    // Scrolling past the top boundary must detect GPUI's clamp and settle immediately.
    scroll_handle.set_offset(point(px(0.), px(0.)));
    cx.update_window(window, |_, window, cx| {
        window.draw(cx).clear(cx);
        window.dispatch_event(
            gpui::PlatformInput::Scroll(ScrollEvent {
                position: point(px(50.), px(50.)),
                delta: ScrollDelta::Lines(point(0., 3.)),
                ..ScrollEvent::default()
            }),
            cx,
        );
    })
    .unwrap();

    let mut boundary_frames = 0;
    while cx
        .update_window(window, |_, window, cx| {
            let count = window.simulate_next_frame(cx);
            window.draw(cx).clear(cx);
            count
        })
        .unwrap()
        > 0
    {
        boundary_frames += 1;
        assert!(
            boundary_frames < 10,
            "clamped boundary scroll should settle immediately"
        );
    }
    assert_eq!(scroll_handle.offset().y, px(0.));
}

#[gpui::test]
fn typing_and_ctrl_commands_work_in_picker_inputs_without_list_collision(cx: &mut TestAppContext) {
    let req = PickerRequest {
        mode: PickerMode::OpenFile,
        start_dir: Some(PathBuf::from(r"C:\work")),
        multiple: true,
        ..PickerRequest::default()
    };
    let (view, _reply_slot, vcx) = setup_picker(cx, picker_fs(), req);

    // 1. Ctrl+F focuses the search box; typing + Backspace + Ctrl+A + Backspace must edit the
    // search box cleanly instead of navigating up or selecting all files.
    vcx.simulate_keystrokes("ctrl-f");
    vcx.simulate_input("alpha");
    vcx.run_until_parked();
    let filter_input = view.read_with(vcx, |this, _| this.filter_input_entity());
    assert_eq!(
        filter_input.read_with(vcx, |input, _| input.text().to_owned()),
        "alpha"
    );
    assert_eq!(
        view.read_with(vcx, |this, cx| this.visible_names(cx)),
        vec!["alpha.txt".to_owned()]
    );

    vcx.simulate_keystrokes("backspace");
    vcx.run_until_parked();
    assert_eq!(
        filter_input.read_with(vcx, |input, _| input.text().to_owned()),
        "alph",
        "Backspace in filter box must delete a character, not navigate up"
    );

    vcx.simulate_keystrokes("ctrl-a backspace");
    vcx.run_until_parked();
    assert_eq!(
        filter_input.read_with(vcx, |input, _| input.text().to_owned()),
        "",
        "Ctrl+A + Backspace in filter box must clear text, not select all files"
    );

    // 2. Ctrl+L opens inline path edit with all text selected; typing replaces path and Escape
    // cancels back to breadcrumbs.
    vcx.simulate_keystrokes("ctrl-l");
    vcx.run_until_parked();
    assert!(view.read_with(vcx, |this, _| this.is_editing_path()));
    let path_input = view.read_with(vcx, |this, _| this.path_input_entity());
    assert_eq!(
        path_input.read_with(vcx, |input, _| input.text().to_owned()),
        r"C:\work"
    );
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(!view.read_with(vcx, |this, _| this.is_editing_path()));
}

#[gpui::test]
fn deep_search_finds_files_in_subfolders_and_confirms(cx: &mut TestAppContext) {
    let req = PickerRequest {
        mode: PickerMode::OpenFile,
        start_dir: Some(PathBuf::from(r"C:\work")),
        ..PickerRequest::default()
    };
    let (view, reply_slot, vcx) = setup_picker(cx, picker_fs(), req);

    // Enable recursive Deep Search and search for a file nested inside `C:\work\sub\deep.txt`.
    view.update(vcx, |this, cx| {
        this.set_deep_search(true, cx);
        this.set_filter_query("deep", cx);
    });

    wait(vcx, "deep search finds nested file", |cx| {
        view.read_with(cx, |this, cx| {
            !this.is_deep_searching(cx) && this.visible_names(cx).contains(&"deep.txt".to_owned())
        })
    });

    vcx.dispatch_action(PickerConfirm);
    vcx.run_until_parked();

    let reply = reply_slot
        .borrow()
        .clone()
        .expect("deep search confirm produces PickerReply");
    assert!(reply.ok);
    assert_eq!(
        reply.paths,
        vec![Path::new(r"C:\work").join("sub").join("deep.txt")]
    );
}

#[gpui::test]
fn smart_query_syntax_filters_by_extension_kind_and_exclusion(cx: &mut TestAppContext) {
    let req = PickerRequest {
        mode: PickerMode::OpenFile,
        start_dir: Some(PathBuf::from(r"C:\work")),
        ..PickerRequest::default()
    };
    let (view, _reply_slot, vcx) = setup_picker(cx, picker_fs(), req);

    // Extension + exclusion token: `ext:txt -beta` matches only `alpha.txt`.
    view.update(vcx, |this, cx| this.set_filter_query("ext:txt -beta", cx));
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |this, cx| this.visible_names(cx)),
        vec!["alpha.txt".to_owned()]
    );

    // Kind token: `type:image` matches only `photo.png`.
    view.update(vcx, |this, cx| this.set_filter_query("type:image", cx));
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |this, cx| this.visible_names(cx)),
        vec!["photo.png".to_owned()]
    );

    // Quick kind pill: `Images` filters without any query text.
    view.update(vcx, |this, cx| {
        this.set_filter_query("", cx);
        this.set_kind_filter(crate::picker::PickerKindFilter::Images, cx);
    });
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |this, cx| this.visible_names(cx)),
        vec!["photo.png".to_owned()]
    );
}

#[gpui::test]
fn grid_metrics_stay_uniform_and_sidebar_deduplicates_places(cx: &mut TestAppContext) {
    let req = PickerRequest {
        mode: PickerMode::OpenFolder,
        start_dir: Some(PathBuf::from(r"C:\work")),
        ..PickerRequest::default()
    };
    let (view, _reply_slot, vcx) = setup_picker(cx, picker_fs(), req);

    // Folder picker defaults to visual Grid mode with uniform fixed-width columns.
    assert_eq!(
        view.read_with(vcx, |this, _| this.view_mode()),
        crate::picker::PickerViewMode::Grid
    );
    let (cols, tile_w, gap, side_pad) = view.read_with(vcx, |this, _| this.grid_metrics());
    assert!((3..=8).contains(&cols), "unexpected cols={cols}");
    assert!(
        f32::from(tile_w) >= 96.,
        "tile_w should be fixed and readable, got {tile_w:?}"
    );
    assert!(f32::from(gap) > 0.);
    assert!(f32::from(side_pad) >= 12.);

    // Merging OS places upgrades matching Favorites' icons and removes duplicates from Places
    // and Recent so no folder ever appears in two sidebar sections.
    view.update(vcx, |this, _| {
        this.favorites = vec![crate::picker::SidebarItem {
            label: "Downloads".to_owned(),
            path: PathBuf::from(r"C:\Users\me\Downloads"),
            icon: crate::assets::Icon::Folder,
        }];
        this.recents = vec![
            crate::picker::SidebarItem {
                label: "Downloads".to_owned(),
                path: PathBuf::from(r"C:\Users\me\Downloads"),
                icon: crate::assets::Icon::Folder,
            },
            crate::picker::SidebarItem {
                label: "Projects".to_owned(),
                path: PathBuf::from(r"C:\Projects"),
                icon: crate::assets::Icon::Folder,
            },
        ];
        this.merge_sidebar_places(vec![
            crate::shell::Place {
                label: "Downloads".to_owned(),
                path: PathBuf::from(r"C:\Users\me\Downloads"),
                kind: crate::shell::PlaceKind::Folder(crate::shell::KnownFolder::Downloads),
            },
            crate::shell::Place {
                label: "Documents".to_owned(),
                path: PathBuf::from(r"C:\Users\me\Documents"),
                kind: crate::shell::PlaceKind::Folder(crate::shell::KnownFolder::Documents),
            },
        ]);
    });

    view.read_with(vcx, |this, _| {
        assert_eq!(this.favorites.len(), 1);
        assert_eq!(this.favorites[0].icon, crate::assets::Icon::KfDownload);
        assert_eq!(this.quick_places.len(), 1);
        assert_eq!(this.quick_places[0].label, "Documents");
        assert_eq!(this.recents.len(), 1);
        assert_eq!(this.recents[0].label, "Projects");
    });
}
