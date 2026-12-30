// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Rendering for the Arke Picker modal window: serene two-pane layout with full-color sidebar
//! navigation, unified quiet top bar (navigation, borderless breadcrumbs, inline search pill,
//! sort popover, new folder), clickable sortable column headers, virtualized details rows with
//! default-app logos, and a balanced action footer.

use std::ops::Range;

use arke_core::SortColumn;
use arke_core::file_look::Look;
use arke_core::filetype::file_kind;
use arke_core::format::{format_count, format_size_column, type_label};
use gpui::{
    AnyElement, Context, Focusable as _, FontWeight, InteractiveElement as _, MouseButton,
    MouseDownEvent, Pixels, Render, SharedString, Window, div, img, prelude::*, svg, uniform_list,
};

use super::{
    CONTEXT, PAGE_STEP, PickerBack, PickerCancel, PickerConfirm, PickerEditPath, PickerEnter,
    PickerExtendDown, PickerExtendUp, PickerFocusFilter, PickerForward, PickerGoUp, PickerMoveDown,
    PickerMoveEnd, PickerMoveHome, PickerMoveUp, PickerNav, PickerNewFolder,
    PickerOpenSelectedFolder, PickerPageDown, PickerPageUp, PickerRefresh, PickerSelectAll,
    PickerView, SidebarItem, default_cancel_label, default_ok_label, default_title,
};
use crate::assets::{self, Icon};
use crate::chrome::ChromeExt as _;
use crate::components::{Button, ButtonSize, ButtonVariant, IconButton, IconButtonSize};
use crate::explorer::header::{SortedBy, label_cell};
use crate::file_icons;
use crate::folder_icon::folder_icon;
use crate::media::{MediaKey, icon_source_px};
use crate::theme::{self, UiFont as _};

impl Render for PickerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = default_title(&self.request);
        let ok_label = default_ok_label(&self.request);
        let cancel_label = default_cancel_label(&self.request);

        let root = div()
            .id("arke-picker-root")
            .debug_selector(|| "arke-picker-root".to_owned())
            .key_context(CONTEXT)
            .track_focus(&self.list_focus)
            .size_full()
            .flex()
            .flex_row()
            .bg(theme::frame())
            .text_color(theme::text())
            .ui_font()
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                this.handle_type_to_filter(event, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerMoveUp, _, cx| {
                this.move_cursor(-1, false, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerMoveDown, _, cx| {
                this.move_cursor(1, false, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerExtendUp, _, cx| {
                this.move_cursor(-1, true, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerExtendDown, _, cx| {
                this.move_cursor(1, true, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerMoveHome, _, cx| {
                if !this.visible.is_empty() {
                    this.select_single(0, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PickerMoveEnd, _, cx| {
                if let Some(last) = this.visible.len().checked_sub(1) {
                    this.select_single(last, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PickerPageUp, _, cx| {
                this.move_cursor(-(PAGE_STEP as isize), false, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerPageDown, _, cx| {
                this.move_cursor(PAGE_STEP as isize, false, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerEnter, window, cx| {
                if this.request.mode.is_folder() {
                    this.confirm(window, cx);
                } else if let Some(cur) = this.cursor {
                    this.activate_row(cur, window, cx);
                } else {
                    this.confirm(window, cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &PickerOpenSelectedFolder, window, cx| {
                    if let Some(cur) = this.cursor
                        && let Some(entry) = this.entry_at(cur).cloned()
                        && entry.is_dir_like()
                    {
                        let folder = this.current_dir.join(&*entry.name);
                        this.navigate(folder, PickerNav::Push, cx);
                        window.focus(&this.list_focus, cx);
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &PickerConfirm, window, cx| {
                this.confirm(window, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerGoUp, _, cx| {
                this.go_up(cx);
            }))
            .on_action(cx.listener(|this, _: &PickerBack, _, cx| {
                this.go_back(cx);
            }))
            .on_action(cx.listener(|this, _: &PickerForward, _, cx| {
                this.go_forward(cx);
            }))
            .on_action(cx.listener(|this, _: &PickerRefresh, _, cx| {
                this.refresh(cx);
            }))
            .on_action(cx.listener(|this, _: &PickerEditPath, window, cx| {
                this.start_edit_path(window, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerFocusFilter, window, cx| {
                let focus = this.filter_input.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerNewFolder, window, cx| {
                this.start_new_folder(window, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerSelectAll, _, cx| {
                if this.request.multiple && !this.visible.is_empty() {
                    this.selected = (0..this.visible.len()).collect();
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &PickerCancel, window, cx| {
                if this.sort_menu_open {
                    this.sort_menu_open = false;
                    cx.notify();
                } else if this.filter_menu_open {
                    this.filter_menu_open = false;
                    cx.notify();
                } else if this.overwrite.is_some() {
                    this.overwrite = None;
                    cx.notify();
                } else if this.creating_folder {
                    this.creating_folder = false;
                    window.focus(&this.list_focus, cx);
                    cx.notify();
                } else if this.editing_path {
                    this.editing_path = false;
                    window.focus(&this.list_focus, cx);
                    cx.notify();
                } else if !this.filter_input.read(cx).text().is_empty() {
                    this.filter_input
                        .update(cx, |input, cx| input.set_text("", cx));
                    this.rebuild_visible(cx);
                    cx.notify();
                } else {
                    this.cancel(window, cx);
                }
            }));

        root.child(self.render_sidebar_pane(&title, cx))
            .child(self.render_main_pane(&ok_label, &cancel_label, window, cx))
    }
}

impl PickerView {
    /// Full-height left sidebar: calm window title on top, followed by cleanly separated groups
    /// with full-color known-folder and drive icons.
    fn render_sidebar_pane(&self, title: &str, cx: &mut Context<Self>) -> AnyElement {
        let mut nav = div()
            .id("picker-sidebar")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .px(theme::s_8())
            .pb(theme::s_12())
            .gap(theme::s_16())
            .overflow_y_scroll();

        if !self.favorites.is_empty() {
            nav = nav.child(self.render_sidebar_section("Favorites", "fav", &self.favorites, cx));
        }
        if !self.quick_places.is_empty() {
            nav =
                nav.child(self.render_sidebar_section("Folders", "quick", &self.quick_places, cx));
        }
        if !self.drives.is_empty() {
            nav = nav.child(self.render_sidebar_section("Drives", "drive", &self.drives, cx));
        }
        if !self.recents.is_empty() {
            nav = nav.child(self.render_sidebar_section("Recent", "recent", &self.recents, cx));
        }

        div()
            .id("picker-sidebar-pane")
            .w(theme::width_for_text(204.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("picker-title-drag")
                    .h(theme::h_bar())
                    .flex_none()
                    .flex()
                    .items_center()
                    .px(theme::s_16())
                    .caption_area(gpui::WindowControlArea::Drag)
                    .child(
                        div()
                            .text_size(theme::fs_15())
                            .font_weight(theme::FW_STRONG)
                            .text_color(theme::text())
                            .truncate()
                            .child(SharedString::from(title.to_owned())),
                    ),
            )
            .child(nav)
            .into_any_element()
    }

    fn render_sidebar_section(
        &self,
        heading: &str,
        id_prefix: &'static str,
        items: &[SidebarItem],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut section = div().flex().flex_col().gap(theme::s_2()).child(
            div()
                .px(theme::s_8())
                .pb(theme::s_4())
                .text_size(theme::fs_11())
                .font_weight(theme::FW_STRONG)
                .text_color(theme::text_subtle())
                .child(SharedString::from(heading.to_owned())),
        );
        for (ix, item) in items.iter().enumerate() {
            let active = self.current_dir == item.path;
            let target = item.path.clone();
            let icon_color = if active {
                theme::text()
            } else {
                theme::text_muted()
            };
            section = section.child(
                div()
                    .id((id_prefix, ix))
                    .h(theme::h_row_tight())
                    .px(theme::s_8())
                    .rounded(theme::r_row())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .cursor_pointer()
                    .bg(if active {
                        theme::wash_strong()
                    } else {
                        theme::clear()
                    })
                    .hover(|s| if active { s } else { s.bg(theme::wash()) })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            this.navigate(target.clone(), PickerNav::Push, cx);
                            window.focus(&this.list_focus, cx);
                        }),
                    )
                    .child(assets::place_visual(
                        &item.path,
                        item.icon,
                        theme::icon(),
                        icon_color,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(theme::fs_13())
                            .font_weight(if active {
                                theme::FW_STRONG
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if active {
                                theme::text()
                            } else {
                                theme::text_muted()
                            })
                            .truncate()
                            .child(SharedString::from(item.label.clone())),
                    ),
            );
        }
        section.into_any_element()
    }

    /// Elevated right content sheet: unified quiet header bar, clickable column headers,
    /// breathable file list, floating sort/filter popovers, and balanced action footer.
    fn render_main_pane(
        &mut self,
        ok_label: &str,
        cancel_label: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut sheet = div()
            .id("picker-paper")
            .relative()
            .size_full()
            .rounded(theme::r_paper())
            .bg(theme::paper())
            .border_1()
            .border_color(theme::line())
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(self.render_header_bar(cx))
            .children(self.render_new_folder_bar(cx))
            .children(self.render_overwrite_bar(cx))
            .child(self.render_column_headers(cx))
            .child(self.render_list_body(window, cx))
            .child(self.render_footer(ok_label, cancel_label, cx));

        if self.sort_menu_open {
            sheet = sheet.child(self.render_sort_popover(cx));
        }
        if self.filter_menu_open && !self.request.filters.is_empty() {
            sheet = sheet.child(self.render_filter_popover(cx));
        }

        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .py(theme::s_8())
            .pr(theme::s_8())
            .child(sheet)
            .into_any_element()
    }

    fn render_header_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let can_back = !self.back_stack.is_empty();
        let can_forward = !self.forward_stack.is_empty();
        let can_up = self
            .current_dir
            .parent()
            .is_some_and(|p| p != self.current_dir.as_path());
        let filter_has_text = !self.filter_input.read(cx).text().is_empty();
        let sort_dir = if self.sort.ascending { "↑" } else { "↓" };
        let sort_caption = format!("{} {sort_dir}", self.sort_label());

        div()
            .id("picker-toolbar")
            .h(theme::h_bar())
            .flex_none()
            .flex()
            .items_center()
            .px(theme::s_8())
            .gap(theme::s_4())
            .border_b_1()
            .border_color(theme::line())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(theme::s_2())
                    .child(
                        IconButton::new("picker-back", Icon::ArrowLeft, "Back")
                            .size(IconButtonSize::Small)
                            .quiet()
                            .disabled(!can_back)
                            .on_click(cx.listener(|this, _, _, cx| this.go_back(cx))),
                    )
                    .child(
                        IconButton::new("picker-forward", Icon::ArrowRight, "Forward")
                            .size(IconButtonSize::Small)
                            .quiet()
                            .disabled(!can_forward)
                            .on_click(cx.listener(|this, _, _, cx| this.go_forward(cx))),
                    )
                    .child(
                        IconButton::new("picker-up", Icon::ArrowUp, "Up")
                            .size(IconButtonSize::Small)
                            .quiet()
                            .disabled(!can_up)
                            .on_click(cx.listener(|this, _, _, cx| this.go_up(cx))),
                    ),
            )
            .child(self.render_path_bar(cx))
            .child(
                div()
                    .id("picker-filter-box")
                    .w(theme::width_for_text(168.))
                    .h(theme::h_ctl_sm())
                    .flex_none()
                    .flex()
                    .items_center()
                    .px(theme::s_8())
                    .gap(theme::s_4())
                    .rounded(theme::r_8())
                    .bg(theme::wash())
                    .child(
                        svg()
                            .path(Icon::Search.path())
                            .size(theme::icon_sm())
                            .flex_none()
                            .text_color(theme::text_subtle()),
                    )
                    .child(div().flex_1().min_w_0().child(self.filter_input.clone()))
                    .when(filter_has_text, |d| {
                        d.child(
                            IconButton::new("picker-clear-filter", Icon::Close, "Clear filter")
                                .size(IconButtonSize::Small)
                                .quiet()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.filter_input
                                        .update(cx, |input, cx| input.set_text("", cx));
                                    this.rebuild_visible(cx);
                                    window.focus(&this.list_focus, cx);
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .child(
                Button::new("picker-sort-toggle", sort_caption)
                    .variant(ButtonVariant::Quiet)
                    .size(ButtonSize::Small)
                    .selector("picker-sort-toggle")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sort_menu_open = !this.sort_menu_open;
                        this.filter_menu_open = false;
                        cx.notify();
                    })),
            )
            .child(
                IconButton::new("picker-new-folder", Icon::FolderPlus, "New folder")
                    .size(IconButtonSize::Small)
                    .quiet()
                    .selector("picker-new-folder")
                    .on_click(cx.listener(|this, _, window, cx| this.start_new_folder(window, cx))),
            )
            .child(
                IconButton::new("picker-close", Icon::Close, "Close")
                    .size(IconButtonSize::Small)
                    .quiet()
                    .selector("picker-close")
                    .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
            )
            .into_any_element()
    }

    fn render_path_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.editing_path {
            return div()
                .id("picker-path-edit")
                .flex_1()
                .min_w_0()
                .h(theme::h_ctl_sm())
                .flex()
                .items_center()
                .px(theme::s_8())
                .rounded(theme::r_8())
                .bg(theme::surface())
                .border_1()
                .border_color(theme::signal_line())
                .child(div().flex_1().min_w_0().child(self.path_input.clone()))
                .into_any_element();
        }
        let crumbs = self.breadcrumbs();
        let last_ix = crumbs.len().saturating_sub(1);
        let mut bar = div()
            .id("picker-breadcrumbs")
            .debug_selector(|| "picker-breadcrumbs".to_owned())
            .flex_1()
            .min_w_0()
            .h(theme::h_ctl_sm())
            .flex()
            .items_center()
            .px(theme::s_4())
            .gap(theme::s_2())
            .overflow_hidden();

        for (ix, (label, path)) in crumbs.into_iter().enumerate() {
            if ix > 0 {
                bar = bar.child(
                    svg()
                        .path(Icon::ChevronRight.path())
                        .size(theme::icon_sm())
                        .flex_none()
                        .text_color(theme::text_subtle()),
                );
            }
            let is_last = ix == last_ix;
            bar = bar.child(
                div()
                    .id(("picker-crumb", ix))
                    .flex_none()
                    .px(theme::s_6())
                    .py(theme::s_2())
                    .rounded(theme::r_4())
                    .cursor_pointer()
                    .text_size(theme::fs_13())
                    .font_weight(if is_last {
                        theme::FW_STRONG
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if is_last {
                        theme::text()
                    } else {
                        theme::text_muted()
                    })
                    .hover(|s| s.bg(theme::wash()).text_color(theme::text()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            this.navigate(path.clone(), PickerNav::Push, cx);
                            window.focus(&this.list_focus, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(SharedString::from(label)),
            );
        }

        // Trailing blank space: click to edit path directly, drag to move window.
        bar = bar.child(
            div()
                .id("picker-path-blank")
                .flex_1()
                .h_full()
                .min_w(theme::s_24())
                .cursor_text()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        this.start_edit_path(window, cx);
                    }),
                ),
        );

        bar.into_any_element()
    }

    fn render_column_headers(&self, cx: &mut Context<Self>) -> AnyElement {
        let show_file_cols = !self.request.mode.is_folder();
        let sorted_for = |col: SortColumn| {
            (self.sort.column == col).then_some(SortedBy::alone(self.sort.ascending))
        };

        let mut row = div()
            .id("picker-col-headers")
            .h(theme::h_row_tight())
            .flex_none()
            .flex()
            .items_center()
            .px(theme::s_16())
            .gap(theme::s_12())
            .border_b_1()
            .border_color(theme::line())
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(
                label_cell(
                    "picker-col-name",
                    || "picker-col-name".to_owned(),
                    "Name".into(),
                    sorted_for(SortColumn::Name),
                    true,
                )
                .flex_1()
                .min_w_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.click_sort_column(SortColumn::Name, cx);
                    }),
                ),
            )
            .child(
                label_cell(
                    "picker-col-modified",
                    || "picker-col-modified".to_owned(),
                    "Modified".into(),
                    sorted_for(SortColumn::Modified),
                    true,
                )
                .w(theme::col_modified())
                .flex_none()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.click_sort_column(SortColumn::Modified, cx);
                    }),
                ),
            );

        if show_file_cols {
            row = row
                .child(
                    label_cell(
                        "picker-col-type",
                        || "picker-col-type".to_owned(),
                        "Type".into(),
                        sorted_for(SortColumn::Type),
                        true,
                    )
                    .w(theme::col_type())
                    .flex_none()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            this.click_sort_column(SortColumn::Type, cx);
                        }),
                    ),
                )
                .child(
                    label_cell(
                        "picker-col-size",
                        || "picker-col-size".to_owned(),
                        "Size".into(),
                        sorted_for(SortColumn::Size),
                        true,
                    )
                    .w(theme::col_size())
                    .flex_none()
                    .justify_end()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            this.click_sort_column(SortColumn::Size, cx);
                        }),
                    ),
                );
        }

        row.into_any_element()
    }

    fn render_new_folder_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.creating_folder {
            return None;
        }
        Some(
            div()
                .id("picker-new-folder-bar")
                .debug_selector(|| "picker-new-folder-bar".to_owned())
                .flex_none()
                .px(theme::s_12())
                .py(theme::s_8())
                .bg(theme::surface())
                .border_b_1()
                .border_color(theme::line())
                .flex()
                .items_center()
                .gap(theme::s_8())
                .child(
                    svg()
                        .path(Icon::FolderPlus.path())
                        .size(theme::icon())
                        .flex_none()
                        .text_color(theme::signal()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(theme::h_ctl_sm())
                        .px(theme::s_8())
                        .rounded(theme::r_8())
                        .bg(theme::paper())
                        .border_1()
                        .border_color(theme::signal_line())
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(self.new_folder_input.clone()),
                        ),
                )
                .child(
                    Button::new("picker-create-folder-ok", "Create")
                        .variant(ButtonVariant::Primary)
                        .size(ButtonSize::Small)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.submit_new_folder(window, cx);
                        })),
                )
                .child(
                    Button::new("picker-create-folder-cancel", "Cancel")
                        .variant(ButtonVariant::Quiet)
                        .size(ButtonSize::Small)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.creating_folder = false;
                            window.focus(&this.list_focus, cx);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_overwrite_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let prompt = self.overwrite.as_ref()?;
        let msg = format!("\"{}\" already exists. Replace it?", prompt.name);
        Some(
            div()
                .id("picker-overwrite-bar")
                .debug_selector(|| "picker-overwrite-bar".to_owned())
                .flex_none()
                .px(theme::s_12())
                .py(theme::s_8())
                .bg(theme::surface())
                .border_b_1()
                .border_color(theme::danger())
                .flex()
                .items_center()
                .gap(theme::s_8())
                .child(
                    svg()
                        .path(Icon::Warning.path())
                        .size(theme::icon())
                        .flex_none()
                        .text_color(theme::danger()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(theme::fs_13())
                        .text_color(theme::text())
                        .truncate()
                        .child(SharedString::from(msg)),
                )
                .child(
                    Button::new("picker-overwrite-yes", "Replace")
                        .variant(ButtonVariant::Danger)
                        .size(ButtonSize::Small)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.confirm_save_file(true, window, cx);
                        })),
                )
                .child(
                    Button::new("picker-overwrite-no", "Keep Editing")
                        .variant(ButtonVariant::Quiet)
                        .size(ButtonSize::Small)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.overwrite = None;
                            let focus = this.name_input.read(cx).focus_handle(cx);
                            window.focus(&focus, cx);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    fn render_list_body(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let scale = window.scale_factor();
        let row_count = self.visible.len();
        let content: AnyElement = if let Some(err) = &self.load_error {
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .px(theme::s_24())
                .text_size(theme::fs_13())
                .text_color(theme::danger())
                .child(SharedString::from(err.clone()))
                .into_any_element()
        } else if row_count == 0 {
            let empty_msg = if self.loading {
                "Loading folder..."
            } else if !self.filter_input.read(cx).text().trim().is_empty() {
                "No items match your filter."
            } else if self.request.mode.is_folder() {
                "No subfolders here."
            } else {
                "This folder is empty."
            };
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(theme::fs_13())
                .text_color(theme::text_subtle())
                .child(SharedString::from(empty_msg))
                .into_any_element()
        } else {
            let entity = cx.entity();
            uniform_list(
                "picker-file-list",
                row_count,
                move |range: Range<usize>, _window, cx| {
                    entity.update(cx, |this, cx| this.render_rows(range, scale, cx))
                },
            )
            .size_full()
            .track_scroll(&self.scroll)
            .into_any_element()
        };

        div()
            .flex_1()
            .min_h_0()
            .py(theme::s_4())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    if this.sort_menu_open || this.filter_menu_open {
                        this.sort_menu_open = false;
                        this.filter_menu_open = false;
                        cx.notify();
                    }
                }),
            )
            .child(content)
            .into_any_element()
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let icon_side: Pixels = theme::icon();
        let px_side = icon_source_px(f32::from(icon_side), scale);
        let show_file_cols = !self.request.mode.is_folder();

        let mut badge_keys: Vec<Option<MediaKey>> = Vec::with_capacity(range.len());
        let mut wanted: Vec<MediaKey> = Vec::new();
        for vis_ix in range.clone() {
            let key = self
                .entry_at(vis_ix)
                .and_then(|entry| MediaKey::app_badge(entry, px_side));
            if let Some(ref k) = key
                && !wanted.contains(k)
            {
                wanted.push(k.clone());
            }
            badge_keys.push(key);
        }
        if !wanted.is_empty() {
            let view = cx.entity_id();
            self.media.update(cx, |m, cx| m.want(view, wanted, cx));
        }

        let media = self.media.read(cx);
        let mut rows = Vec::with_capacity(range.len());
        for (offset, vis_ix) in range.enumerate() {
            let Some(entry) = self.entry_at(vis_ix).cloned() else {
                continue;
            };
            let is_selected = self.selected.contains(&vis_ix);
            let is_cursor = self.cursor == Some(vis_ix);
            let app_logo = badge_keys[offset].as_ref().and_then(|k| media.get(k));
            let icon_el: AnyElement = if entry.is_dir_like() {
                folder_icon(&self.media, self.current_dir.join(&*entry.name), icon_side)
                    .into_any_element()
            } else if let Some(logo) = app_logo {
                img(logo)
                    .size(icon_side)
                    .flex_none()
                    .object_fit(gpui::ObjectFit::Contain)
                    .into_any_element()
            } else {
                let look = Look::of(file_kind(&entry), entry.extension());
                file_icons::icon(look, icon_side)
            };

            let modified_label = entry
                .modified
                .map(|t| self.services.shell.format_time_short(t))
                .unwrap_or_default();
            let kind_label = if show_file_cols {
                type_label(&entry)
            } else {
                String::new()
            };
            let size_label = if !show_file_cols || entry.is_dir_like() {
                String::new()
            } else {
                format_size_column(entry.size)
            };

            let row_bg = if is_selected {
                theme::selection()
            } else if is_cursor {
                theme::wash()
            } else {
                theme::clear()
            };

            let mut row = div()
                .id(("picker-row", vis_ix))
                .debug_selector(move || format!("picker-row-{vis_ix}"))
                .h(theme::h_row())
                .mx(theme::s_8())
                .px(theme::s_8())
                .rounded(theme::r_row())
                .flex()
                .items_center()
                .gap(theme::s_12())
                .cursor_pointer()
                .bg(row_bg)
                .hover(|s| if is_selected { s } else { s.bg(theme::wash()) })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        this.sort_menu_open = false;
                        this.filter_menu_open = false;
                        window.focus(&this.list_focus, cx);
                        if event.click_count >= 2 {
                            this.activate_row(vis_ix, window, cx);
                        } else if event.modifiers.control {
                            this.toggle_select(vis_ix, cx);
                        } else if event.modifiers.shift {
                            this.extend_select(vis_ix, cx);
                        } else {
                            this.select_single(vis_ix, cx);
                        }
                    }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(theme::s_8())
                        .child(icon_el)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(theme::fs_13())
                                .text_color(theme::text())
                                .truncate()
                                .child(SharedString::from(entry.name.to_string())),
                        ),
                )
                .child(
                    div()
                        .w(theme::col_modified())
                        .flex_none()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .truncate()
                        .child(SharedString::from(modified_label)),
                );

            if show_file_cols {
                row = row
                    .child(
                        div()
                            .w(theme::col_type())
                            .flex_none()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_subtle())
                            .truncate()
                            .child(SharedString::from(kind_label)),
                    )
                    .child(
                        div()
                            .w(theme::col_size())
                            .flex_none()
                            .flex()
                            .justify_end()
                            .text_size(theme::fs_12())
                            .text_color(theme::text_subtle())
                            .truncate()
                            .child(SharedString::from(size_label)),
                    );
            }

            rows.push(row.into_any_element());
        }
        rows
    }

    /// Floating Sort menu overlay anchored under the header bar (zero layout shift).
    fn render_sort_popover(&self, cx: &mut Context<Self>) -> AnyElement {
        let columns: &[(SortColumn, &str)] = if self.request.mode.is_folder() {
            &[
                (SortColumn::Name, "Name"),
                (SortColumn::Modified, "Date modified"),
                (SortColumn::Created, "Date created"),
            ]
        } else {
            &[
                (SortColumn::Name, "Name"),
                (SortColumn::Modified, "Date modified"),
                (SortColumn::Type, "Type"),
                (SortColumn::Size, "Size"),
                (SortColumn::Created, "Date created"),
                (SortColumn::Extension, "Extension"),
            ]
        };

        let mut menu = div()
            .id("picker-sort-menu")
            .debug_selector(|| "picker-sort-menu".to_owned())
            .absolute()
            .top(theme::h_bar())
            .right(theme::s_8())
            .w(theme::width_for_text(204.))
            .p(theme::s_6())
            .rounded(theme::r_8())
            .bg(theme::surface())
            .border_1()
            .border_color(theme::line_strong())
            .shadow(theme::elev_2())
            .flex()
            .flex_col()
            .gap(theme::s_2())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        for &(col, label) in columns {
            let active = self.sort.column == col;
            menu = menu.child(self.render_menu_option(
                ("picker-sort-col", col as usize),
                label,
                active,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    this.click_sort_column(col, cx);
                    this.sort_menu_open = false;
                    cx.notify();
                }),
            ));
        }

        menu = menu
            .child(
                div()
                    .my(theme::s_4())
                    .border_b_1()
                    .border_color(theme::line()),
            )
            .child(self.render_menu_option(
                ("picker-sort-dir", 0usize),
                "Ascending",
                self.sort.ascending,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.set_sort_direction(true, cx);
                    this.sort_menu_open = false;
                    cx.notify();
                }),
            ))
            .child(self.render_menu_option(
                ("picker-sort-dir", 1usize),
                "Descending",
                !self.sort.ascending,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.set_sort_direction(false, cx);
                    this.sort_menu_open = false;
                    cx.notify();
                }),
            ))
            .child(
                div()
                    .my(theme::s_4())
                    .border_b_1()
                    .border_color(theme::line()),
            )
            .child(self.render_menu_option(
                ("picker-sort-opt", 0usize),
                "Folders first",
                self.sort.always_first,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.toggle_folders_first(cx);
                    this.sort_menu_open = false;
                    cx.notify();
                }),
            ))
            .child(self.render_menu_option(
                ("picker-sort-opt", 1usize),
                "Show hidden files",
                self.show_hidden,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.toggle_show_hidden(cx);
                }),
            ));

        menu.into_any_element()
    }

    /// Floating Filter menu overlay anchored above the footer (zero layout shift).
    fn render_filter_popover(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut menu = div()
            .id("picker-filter-menu")
            .debug_selector(|| "picker-filter-menu".to_owned())
            .absolute()
            .bottom(theme::h_bar())
            .right(theme::s_12())
            .p(theme::s_6())
            .rounded(theme::r_8())
            .bg(theme::surface())
            .border_1()
            .border_color(theme::line_strong())
            .shadow(theme::elev_2())
            .flex()
            .flex_col()
            .gap(theme::s_2())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        for (ix, filter) in self.request.filters.iter().enumerate() {
            let active = ix == self.active_filter;
            let label = format!("{} ({})", filter.name, filter.spec_string());
            menu = menu.child(self.render_menu_option(
                ("picker-filter-opt", ix),
                &label,
                active,
                cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                    this.pick_filter(ix, cx);
                }),
            ));
        }
        menu.into_any_element()
    }

    fn render_menu_option(
        &self,
        id: (&'static str, usize),
        label: &str,
        checked: bool,
        on_down: impl Fn(&MouseDownEvent, &mut Window, &mut gpui::App) + 'static,
    ) -> AnyElement {
        div()
            .id(id)
            .h(theme::h_row_tight())
            .px(theme::s_8())
            .rounded(theme::r_4())
            .flex()
            .items_center()
            .justify_between()
            .gap(theme::s_12())
            .cursor_pointer()
            .bg(if checked {
                theme::wash_strong()
            } else {
                theme::clear()
            })
            .hover(|s| s.bg(theme::wash()))
            .on_mouse_down(MouseButton::Left, on_down)
            .child(
                div()
                    .text_size(theme::fs_13())
                    .font_weight(if checked {
                        theme::FW_STRONG
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(theme::text())
                    .truncate()
                    .child(SharedString::from(label.to_owned())),
            )
            .when(checked, |d| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(theme::fs_12())
                        .font_weight(theme::FW_STRONG)
                        .text_color(theme::signal())
                        .child("✓"),
                )
            })
            .into_any_element()
    }

    fn render_footer(
        &self,
        ok_label: &str,
        cancel_label: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut footer = div()
            .id("picker-footer")
            .flex_none()
            .flex()
            .flex_col()
            .px(theme::s_12())
            .py(theme::s_8())
            .gap(theme::s_6())
            .border_t_1()
            .border_color(theme::line());

        if let Some(err) = &self.status_error {
            footer = footer.child(
                div()
                    .text_size(theme::fs_12())
                    .text_color(theme::danger())
                    .child(SharedString::from(err.clone())),
            );
        }

        let left_slot: AnyElement = if self.request.mode.is_save() {
            let label = self
                .request
                .file_name_label
                .as_deref()
                .map(|s| s.replace('&', ""))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "File name".to_owned());
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(theme::s_8())
                .child(
                    div()
                        .flex_none()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_muted())
                        .child(SharedString::from(label)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(theme::h_ctl())
                        .px(theme::s_8())
                        .rounded(theme::r_8())
                        .bg(theme::surface())
                        .border_1()
                        .border_color(theme::line())
                        .flex()
                        .items_center()
                        .child(div().flex_1().min_w_0().child(self.name_input.clone())),
                )
                .into_any_element()
        } else {
            let summary = self.selection_summary();
            div()
                .flex_1()
                .min_w_0()
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .truncate()
                .child(SharedString::from(summary))
                .into_any_element()
        };

        let mut row = div()
            .flex()
            .items_center()
            .gap(theme::s_8())
            .child(left_slot);

        if !self.request.filters.is_empty() && !self.request.mode.is_folder() {
            let active_name = self
                .request
                .filters
                .get(self.active_filter)
                .map_or_else(|| "All files".to_owned(), |f| f.name.clone());
            row = row.child(
                Button::new("picker-filter-toggle", format!("{active_name} ▾"))
                    .variant(ButtonVariant::Soft)
                    .size(ButtonSize::Regular)
                    .selector("picker-filter-toggle")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.filter_menu_open = !this.filter_menu_open;
                        this.sort_menu_open = false;
                        cx.notify();
                    })),
            );
        }

        row = row
            .child(
                Button::new("picker-cancel", cancel_label.to_owned())
                    .variant(ButtonVariant::Standard)
                    .size(ButtonSize::Regular)
                    .selector("picker-cancel")
                    .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
            )
            .child(
                Button::new("picker-confirm", ok_label.to_owned())
                    .variant(ButtonVariant::Primary)
                    .size(ButtonSize::Regular)
                    .selector("picker-confirm")
                    .on_click(cx.listener(|this, _, window, cx| this.confirm(window, cx))),
            );

        footer.child(row).into_any_element()
    }

    fn selection_summary(&self) -> String {
        let total = self.visible.len();
        let total_label = if total == 1 {
            "1 item".to_owned()
        } else {
            format!("{} items", format_count(total))
        };
        let count = self.selected.len();
        if count == 0 {
            return total_label;
        }
        if count == 1
            && let Some(&ix) = self.selected.iter().next()
            && let Some(entry) = self.entry_at(ix)
        {
            return format!("{total_label} · {}", entry.name);
        }
        format!("{total_label} · {count} selected")
    }
}
