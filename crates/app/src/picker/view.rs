// Copyright (C) 2026 Koimsurai
// SPDX-License-Identifier: AGPL-3.0-only
// Additional terms under section 7 of the license: see NOTICE.

//! Rendering for Arke Picker: Smooth-matched live-blur floating glass islands with zero drop
//! shadows, zero visible borders, subtle 35%-ratio corners, airy 2-tier navigation + Deep Search
//! header, calm floating visual Folder & Media Grid (default for folder picking), crisp Details
//! list, optional Live Preview glass island, and flat floating Sort/Filter popovers.

use std::ops::Range;

use arke_core::SortColumn;
use arke_core::file_look::Look;
use arke_core::filetype::file_kind;
use arke_core::format::{format_count, format_size_column, type_label};
use gpui::{
    AnimationExt as _, AnyElement, Context, Focusable as _, FontWeight, InteractiveElement as _,
    MouseButton, MouseDownEvent, Pixels, Render, SharedString, Window, div, img, prelude::*,
    relative, svg, uniform_list,
};

use super::{
    CONTEXT, LIST_CONTEXT, PAGE_STEP, PickerBack, PickerCancel, PickerConfirm, PickerCopyPath,
    PickerEditPath, PickerEnter, PickerExtendDown, PickerExtendUp, PickerFocusFilter,
    PickerForward, PickerGoUp, PickerKindFilter, PickerMoveDown, PickerMoveEnd, PickerMoveHome,
    PickerMoveLeft, PickerMoveUp, PickerNav, PickerNewFolder, PickerOpenSelectedFolder,
    PickerPageDown, PickerPageUp, PickerRefresh, PickerSelectAll, PickerToggleDeepSearch,
    PickerToggleHidden, PickerTogglePreview, PickerView, PickerViewDetails, PickerViewGrid,
    PickerViewMode, SidebarItem, default_cancel_label, default_ok_label, default_title,
};
use crate::assets::{self, Icon};
use crate::chrome::ChromeExt as _;
use crate::components::{Button, ButtonSize, ButtonVariant, IconButton, IconButtonSize, Keycap};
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
            .size_full()
            .flex()
            .flex_row()
            .p(theme::s_8())
            .gap(theme::s_8())
            .bg(theme::glass_gradient())
            .text_color(theme::text())
            .ui_font()
            // Global picker actions (safe while typing in any TextInput).
            .on_action(cx.listener(|this, _: &PickerMoveUp, _, cx| {
                let step = if this.view_mode == PickerViewMode::Grid {
                    -(this.grid_cols() as isize)
                } else {
                    -1
                };
                this.move_cursor(step, false, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerMoveDown, _, cx| {
                let step = if this.view_mode == PickerViewMode::Grid {
                    this.grid_cols() as isize
                } else {
                    1
                };
                this.move_cursor(step, false, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerPageUp, _, cx| {
                this.move_cursor(-(PAGE_STEP as isize), false, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerPageDown, _, cx| {
                this.move_cursor(PAGE_STEP as isize, false, cx);
            }))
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
                this.focus_filter(window, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerToggleDeepSearch, window, cx| {
                this.toggle_deep_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerToggleHidden, _, cx| {
                this.toggle_show_hidden(cx);
            }))
            .on_action(cx.listener(|this, _: &PickerViewDetails, _, cx| {
                this.set_view_mode(PickerViewMode::Details, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerViewGrid, _, cx| {
                this.set_view_mode(PickerViewMode::Grid, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerCopyPath, _, cx| {
                this.copy_selected_paths(cx);
            }))
            .on_action(cx.listener(|this, _: &PickerNewFolder, window, cx| {
                this.start_new_folder(window, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerTogglePreview, _, cx| {
                this.toggle_preview(cx);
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
                } else if !this.filter_input.read(cx).text().is_empty() || this.deep_search {
                    this.filter_input
                        .update(cx, |input, cx| input.set_text("", cx));
                    this.set_deep_search(false, cx);
                    this.kind_filter = PickerKindFilter::All;
                    this.rebuild_visible(cx);
                    window.focus(&this.list_focus, cx);
                    cx.notify();
                } else {
                    this.cancel(window, cx);
                }
            }));

        root.child(self.render_sidebar_island(&title, cx))
            .child(self.render_main_island(&ok_label, &cancel_label, window, cx))
            .children(self.render_preview_island(window, cx))
    }
}

impl PickerView {
    /// Left floating Smooth glass island: serene title + mode caption, cleanly spaced navigation
    /// groups with full-color known-folder/drive icons, and Smooth's vertical accent running bar.
    fn render_sidebar_island(&self, title: &str, cx: &mut Context<Self>) -> AnyElement {
        let subtitle = if self.request.mode.is_folder() {
            if self.request.multiple {
                "Choose one or more folders"
            } else {
                "Choose a folder"
            }
        } else if self.request.mode.is_save() {
            "Choose save location"
        } else if self.request.multiple {
            "Choose one or more files"
        } else {
            "Choose a file"
        };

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
            nav = nav.child(self.render_sidebar_section("Places", "quick", &self.quick_places, cx));
        }
        if !self.drives.is_empty() {
            nav = nav.child(self.render_sidebar_section("Drives", "drive", &self.drives, cx));
        }
        if !self.recents.is_empty() {
            nav = nav.child(self.render_sidebar_section("Recent", "recent", &self.recents, cx));
        }

        div()
            .id("picker-sidebar-pane")
            .w(theme::width_for_text(212.))
            .flex_none()
            .h_full()
            .rounded(theme::r_paper())
            .bg(theme::glass_card())
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .id("picker-title-drag")
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(theme::s_2())
                    .px(theme::s_16())
                    .pt(theme::s_16())
                    .pb(theme::s_12())
                    .caption_area(gpui::WindowControlArea::Drag)
                    .child(
                        div()
                            .text_size(theme::fs_15())
                            .font_weight(theme::FW_STRONG)
                            .text_color(theme::text())
                            .truncate()
                            .child(SharedString::from(title.to_owned())),
                    )
                    .child(
                        div()
                            .text_size(theme::fs_11())
                            .text_color(theme::text_subtle())
                            .truncate()
                            .child(subtitle),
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
                    .relative()
                    .h(theme::scaled_px(32.))
                    .px(theme::s_12())
                    .rounded(theme::r_row())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .cursor_pointer()
                    .bg(if active {
                        theme::glass_hover()
                    } else {
                        theme::clear()
                    })
                    .hover(|s| s.bg(theme::glass_hover()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            this.navigate(target.clone(), PickerNav::Push, cx);
                            window.focus(&this.list_focus, cx);
                        }),
                    )
                    // Smooth's subtle vertical line running indicator on the active sidebar place.
                    .when(active, |d| {
                        d.child(
                            div()
                                .absolute()
                                .left(theme::s_2())
                                .w(theme::s_2())
                                .h(theme::s_16())
                                .rounded(theme::R_FULL)
                                .bg(theme::signal()),
                        )
                    })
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

    /// Center floating Smooth glass island: spacious 2-tier navigation + Deep Search header,
    /// optional Kind Pill strip, floating Visual Grid or Details list, flat popovers, and footer.
    fn render_main_island(
        &mut self,
        ok_label: &str,
        cancel_label: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let show_search_strip = self.deep_search
            || !self.filter_input.read(cx).text().trim().is_empty()
            || self.kind_filter != PickerKindFilter::All
            || self
                .filter_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window);

        let mut sheet = div()
            .id("picker-paper")
            .relative()
            .flex_1()
            .min_w_0()
            .h_full()
            .rounded(theme::r_paper())
            .bg(theme::glass_card())
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(self.render_header_bar(window, cx))
            .when(show_search_strip, |d| d.child(self.render_search_strip(cx)))
            .children(self.render_new_folder_bar(window, cx))
            .children(self.render_overwrite_bar(cx))
            .when(self.view_mode == PickerViewMode::Details, |d| {
                d.child(self.render_column_headers(cx))
            })
            .child(self.render_list_body(window, cx))
            .child(self.render_footer(ok_label, cancel_label, window, cx));

        if self.sort_menu_open {
            sheet = sheet.child(self.render_sort_popover(cx));
        }
        if self.filter_menu_open && !self.request.filters.is_empty() {
            sheet = sheet.child(self.render_filter_popover(cx));
        }

        sheet.into_any_element()
    }

    /// Airy 2-tier Smooth header:
    /// - Tier 1: Back/Forward/Up + full-width breathable Breadcrumb trail + Preview & Close
    /// - Tier 2: Generous Smooth Search + Deep toggle pill + Grid/List switch + Sort + New Folder
    fn render_header_bar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let can_back = !self.back_stack.is_empty();
        let can_forward = !self.forward_stack.is_empty();
        let can_up = self
            .current_dir
            .parent()
            .is_some_and(|p| p != self.current_dir.as_path());
        let filter_has_text = !self.filter_input.read(cx).text().is_empty();
        let filter_focused = self
            .filter_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        let sort_dir = if self.sort.ascending { "↑" } else { "↓" };
        let sort_caption = format!("{} {sort_dir}", self.sort_label());
        let is_details = self.view_mode == PickerViewMode::Details;
        let is_folder_mode = self.request.mode.is_folder();
        let deep_on = self.deep_search;

        let nav_row = div()
            .id("picker-nav-row")
            .h(theme::h_bar())
            .flex_none()
            .flex()
            .items_center()
            .px(theme::s_12())
            .gap(theme::s_6())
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
            .child(self.render_path_bar(window, cx))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(theme::s_4())
                    .child(
                        IconButton::new("picker-preview-toggle", Icon::Preview, "Preview pane")
                            .size(IconButtonSize::Small)
                            .quiet()
                            .selected(self.preview_open)
                            .selector("picker-preview-toggle")
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_preview(cx))),
                    )
                    .child(
                        IconButton::new("picker-close", Icon::Close, "Close")
                            .size(IconButtonSize::Small)
                            .quiet()
                            .selector("picker-close")
                            .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx))),
                    ),
            );

        let details_btn = div()
            .id("picker-view-details")
            .debug_selector(|| "picker-view-details".to_owned())
            .h(theme::h_ctl_xs())
            .px(theme::s_6())
            .rounded(theme::r_4())
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .bg(if is_details {
                theme::glass_raised()
            } else {
                theme::clear()
            })
            .hover(|s| {
                if is_details {
                    s
                } else {
                    s.bg(theme::glass_hover())
                }
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.set_view_mode(PickerViewMode::Details, cx);
                }),
            )
            .child(
                svg()
                    .path(Icon::ViewList.path())
                    .size(theme::icon_sm())
                    .text_color(if is_details {
                        theme::text()
                    } else {
                        theme::text_muted()
                    }),
            );

        let grid_btn = div()
            .id("picker-view-grid")
            .debug_selector(|| "picker-view-grid".to_owned())
            .h(theme::h_ctl_xs())
            .px(theme::s_6())
            .rounded(theme::r_4())
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .bg(if !is_details {
                theme::glass_raised()
            } else {
                theme::clear()
            })
            .hover(|s| {
                if !is_details {
                    s
                } else {
                    s.bg(theme::glass_hover())
                }
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, _, cx| {
                    this.set_view_mode(PickerViewMode::Grid, cx);
                }),
            )
            .child(
                svg()
                    .path(Icon::ViewGrid.path())
                    .size(theme::icon_sm())
                    .text_color(if !is_details {
                        theme::text()
                    } else {
                        theme::text_muted()
                    }),
            );

        let view_switch = div()
            .id("picker-view-switch")
            .flex_none()
            .flex()
            .items_center()
            .p(theme::s_2())
            .gap(theme::s_2())
            .rounded(theme::r_8())
            .bg(theme::glass_track())
            .when(is_folder_mode, |d| d.child(grid_btn).child(details_btn))
            .when(!is_folder_mode, |d| {
                d.child(
                    div()
                        .id("picker-view-details")
                        .debug_selector(|| "picker-view-details".to_owned())
                        .h(theme::h_ctl_xs())
                        .px(theme::s_6())
                        .rounded(theme::r_4())
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .bg(if is_details {
                            theme::glass_raised()
                        } else {
                            theme::clear()
                        })
                        .hover(|s| {
                            if is_details {
                                s
                            } else {
                                s.bg(theme::glass_hover())
                            }
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                this.set_view_mode(PickerViewMode::Details, cx);
                            }),
                        )
                        .child(
                            svg()
                                .path(Icon::ViewList.path())
                                .size(theme::icon_sm())
                                .text_color(if is_details {
                                    theme::text()
                                } else {
                                    theme::text_muted()
                                }),
                        ),
                )
                .child(
                    div()
                        .id("picker-view-grid")
                        .debug_selector(|| "picker-view-grid".to_owned())
                        .h(theme::h_ctl_xs())
                        .px(theme::s_6())
                        .rounded(theme::r_4())
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .bg(if !is_details {
                            theme::glass_raised()
                        } else {
                            theme::clear()
                        })
                        .hover(|s| {
                            if !is_details {
                                s
                            } else {
                                s.bg(theme::glass_hover())
                            }
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                this.set_view_mode(PickerViewMode::Grid, cx);
                            }),
                        )
                        .child(
                            svg()
                                .path(Icon::ViewGrid.path())
                                .size(theme::icon_sm())
                                .text_color(if !is_details {
                                    theme::text()
                                } else {
                                    theme::text_muted()
                                }),
                        ),
                )
            });

        let new_folder_ctl: AnyElement = if is_folder_mode {
            Button::new("picker-new-folder", "+ New folder")
                .variant(ButtonVariant::Soft)
                .size(ButtonSize::Small)
                .selector("picker-new-folder")
                .on_click(cx.listener(|this, _, window, cx| this.start_new_folder(window, cx)))
                .into_any_element()
        } else {
            IconButton::new("picker-new-folder", Icon::FolderPlus, "New folder")
                .size(IconButtonSize::Small)
                .quiet()
                .selector("picker-new-folder")
                .on_click(cx.listener(|this, _, window, cx| this.start_new_folder(window, cx)))
                .into_any_element()
        };

        let command_row = div()
            .id("picker-command-row")
            .flex_none()
            .flex()
            .items_center()
            .px(theme::s_12())
            .pb(theme::s_12())
            .gap(theme::s_8())
            // Wide, calm Smooth Search + Deep Search toggle bar.
            .child(
                div()
                    .id("picker-filter-box")
                    .flex_1()
                    .min_w_0()
                    .h(theme::scaled_px(34.))
                    .flex()
                    .items_center()
                    .pl(theme::s_12())
                    .pr(theme::s_4())
                    .gap(theme::s_8())
                    .rounded(theme::r_8())
                    .border_1()
                    .border_color(if filter_focused || deep_on {
                        theme::signal()
                    } else {
                        theme::clear()
                    })
                    .bg(theme::glass_well())
                    .cursor_text()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, window, cx| {
                            let focus = this.filter_input.read(cx).focus_handle(cx);
                            if !focus.is_focused(window) {
                                window.focus(&focus, cx);
                            }
                        }),
                    )
                    .child(
                        svg()
                            .path(if deep_on {
                                Icon::Subfolders.path()
                            } else {
                                Icon::Search.path()
                            })
                            .size(theme::icon_sm())
                            .flex_none()
                            .text_color(if deep_on || filter_focused {
                                theme::signal()
                            } else {
                                theme::text_subtle()
                            }),
                    )
                    .child(div().flex_1().min_w_0().child(self.filter_input.clone()))
                    .when(filter_has_text, |d| {
                        d.child(
                            IconButton::new("picker-clear-filter", Icon::Close, "Clear search")
                                .size(IconButtonSize::Small)
                                .quiet()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.filter_input
                                        .update(cx, |input, cx| input.set_text("", cx));
                                    this.set_deep_search(false, cx);
                                    this.kind_filter = PickerKindFilter::All;
                                    this.rebuild_visible(cx);
                                    window.focus(&this.list_focus, cx);
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        div()
                            .id("picker-deep-toggle")
                            .debug_selector(|| "picker-deep-toggle".to_owned())
                            .flex_none()
                            .px(theme::s_8())
                            .py(theme::s_4())
                            .rounded(theme::r_4())
                            .cursor_pointer()
                            .text_size(theme::fs_11())
                            .font_weight(theme::FW_STRONG)
                            .bg(if deep_on {
                                theme::signal()
                            } else {
                                theme::glass_track()
                            })
                            .text_color(if deep_on {
                                theme::on_signal()
                            } else {
                                theme::text_muted()
                            })
                            .hover(|s| {
                                if deep_on {
                                    s
                                } else {
                                    s.bg(theme::glass_raised()).text_color(theme::text())
                                }
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                                    this.toggle_deep_search(window, cx);
                                    cx.stop_propagation();
                                }),
                            )
                            .child("Deep"),
                    ),
            )
            .child(view_switch)
            .child(
                Button::new("picker-sort-toggle", sort_caption)
                    .variant(ButtonVariant::Soft)
                    .size(ButtonSize::Small)
                    .selector("picker-sort-toggle")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sort_menu_open = !this.sort_menu_open;
                        this.filter_menu_open = false;
                        cx.notify();
                    })),
            )
            .child(new_folder_ctl);

        div()
            .id("picker-toolbar")
            .flex_none()
            .flex()
            .flex_col()
            .child(nav_row)
            .child(command_row)
            .into_any_element()
    }

    /// Calm Smooth search strip shown while filtering or running Deep Search: lets the user switch
    /// between This Folder / Deep Subfolders, tap kind filters, and see live scan counts.
    fn render_search_strip(&self, cx: &mut Context<Self>) -> AnyElement {
        let deep_on = self.deep_search;
        let scanning = self.is_deep_scanning(cx);
        let status_text = if self.is_deep_active(cx) {
            if let Some(res) = &self.deep_results {
                let shown = self.deep_hits.len();
                if res.searching {
                    format!(
                        "Scanning… {} found ({} checked)",
                        format_count(shown),
                        format_count(res.scanned as usize),
                    )
                } else {
                    format!(
                        "{} match{} in subfolders",
                        format_count(shown),
                        if shown == 1 { "" } else { "es" },
                    )
                }
            } else {
                "Starting deep search…".to_owned()
            }
        } else if deep_on {
            "Search subfolders (ext:, type:, >size, content:)".to_owned()
        } else {
            let count = self.visible.len();
            format!(
                "{} match{}",
                format_count(count),
                if count == 1 { "" } else { "es" },
            )
        };

        let mut pills = div()
            .flex()
            .items_center()
            .gap(theme::s_4())
            .overflow_hidden();
        if !self.request.mode.is_folder() {
            for kind in PickerKindFilter::ALL {
                let active = self.kind_filter == kind;
                pills = pills.child(
                    div()
                        .id(("picker-kind-pill", kind as usize))
                        .flex_none()
                        .px(theme::s_8())
                        .py(theme::s_2())
                        .rounded(theme::r_4())
                        .cursor_pointer()
                        .text_size(theme::fs_11())
                        .font_weight(if active {
                            theme::FW_STRONG
                        } else {
                            FontWeight::NORMAL
                        })
                        .bg(if active {
                            theme::signal_tint()
                        } else {
                            theme::glass_hover()
                        })
                        .border_1()
                        .border_color(if active {
                            theme::signal()
                        } else {
                            theme::clear()
                        })
                        .text_color(if active {
                            theme::text()
                        } else {
                            theme::text_muted()
                        })
                        .hover(|s| {
                            if active {
                                s
                            } else {
                                s.bg(theme::glass_track()).text_color(theme::text())
                            }
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                                this.set_kind_filter(kind, cx);
                            }),
                        )
                        .child(kind.label()),
                );
            }
        }

        div()
            .id("picker-search-strip")
            .flex_none()
            .mx(theme::s_12())
            .mb(theme::s_8())
            .px(theme::s_8())
            .py(theme::s_6())
            .rounded(theme::r_8())
            .bg(theme::glass_well())
            .flex()
            .items_center()
            .justify_between()
            .gap(theme::s_8())
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(theme::s_6())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .p(theme::s_2())
                            .gap(theme::s_2())
                            .rounded(theme::r_8())
                            .bg(theme::glass_track())
                            .child(
                                div()
                                    .id("picker-scope-here")
                                    .px(theme::s_8())
                                    .py(theme::s_2())
                                    .rounded(theme::r_4())
                                    .cursor_pointer()
                                    .text_size(theme::fs_11())
                                    .font_weight(if !deep_on {
                                        theme::FW_STRONG
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .bg(if !deep_on {
                                        theme::glass_raised()
                                    } else {
                                        theme::clear()
                                    })
                                    .text_color(if !deep_on {
                                        theme::text()
                                    } else {
                                        theme::text_muted()
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                            this.set_deep_search(false, cx);
                                        }),
                                    )
                                    .child("This folder"),
                            )
                            .child(
                                div()
                                    .id("picker-scope-deep")
                                    .px(theme::s_8())
                                    .py(theme::s_2())
                                    .rounded(theme::r_4())
                                    .cursor_pointer()
                                    .text_size(theme::fs_11())
                                    .font_weight(if deep_on {
                                        theme::FW_STRONG
                                    } else {
                                        FontWeight::NORMAL
                                    })
                                    .bg(if deep_on {
                                        theme::signal()
                                    } else {
                                        theme::clear()
                                    })
                                    .text_color(if deep_on {
                                        theme::on_signal()
                                    } else {
                                        theme::text_muted()
                                    })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                                            this.set_deep_search(true, cx);
                                        }),
                                    )
                                    .child("Deep subfolders"),
                            ),
                    )
                    .child(pills),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(theme::fs_11())
                    .font_weight(if scanning {
                        theme::FW_STRONG
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if scanning {
                        theme::signal()
                    } else {
                        theme::text_subtle()
                    })
                    .child(SharedString::from(status_text)),
            )
            .into_any_element()
    }

    fn render_path_bar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        if self.editing_path {
            let focused = self.path_input.read(cx).focus_handle(cx).is_focused(window);
            return div()
                .id("picker-path-edit")
                .flex_1()
                .min_w_0()
                .h(theme::h_ctl_sm())
                .flex()
                .items_center()
                .px(theme::s_12())
                .rounded(theme::r_8())
                .border_1()
                .border_color(if focused {
                    theme::signal()
                } else {
                    theme::clear()
                })
                .bg(theme::glass_well())
                .cursor_text()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, window, cx| {
                        let focus = this.path_input.read(cx).focus_handle(cx);
                        if !focus.is_focused(window) {
                            window.focus(&focus, cx);
                        }
                    }),
                )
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
            .px(theme::s_6())
            .gap(theme::s_2())
            .rounded(theme::r_8())
            .hover(|s| s.bg(theme::glass_hover()))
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
                    .hover(|s| s.bg(theme::glass_track()).text_color(theme::text()))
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

        // Trailing blank space: click to edit path directly.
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
        let deep_active = self.is_deep_active(cx);
        let sorted_for = |col: SortColumn| {
            (!deep_active && self.sort.column == col)
                .then_some(SortedBy::alone(self.sort.ascending))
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
            .border_color(theme::glass_divider())
            .text_size(theme::fs_12())
            .font_weight(theme::FW_STRONG)
            .text_color(theme::text_subtle())
            .child(
                label_cell(
                    "picker-col-name",
                    || "picker-col-name".to_owned(),
                    if deep_active {
                        "Name & Location".into()
                    } else {
                        "Name".into()
                    },
                    sorted_for(SortColumn::Name),
                    !deep_active,
                )
                .flex_1()
                .min_w_0()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        if !this.is_deep_active(cx) {
                            this.click_sort_column(SortColumn::Name, cx);
                        }
                    }),
                ),
            )
            .child(
                label_cell(
                    "picker-col-modified",
                    || "picker-col-modified".to_owned(),
                    "Modified".into(),
                    sorted_for(SortColumn::Modified),
                    !deep_active,
                )
                .w(theme::col_modified())
                .flex_none()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        if !this.is_deep_active(cx) {
                            this.click_sort_column(SortColumn::Modified, cx);
                        }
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
                        !deep_active,
                    )
                    .w(theme::col_type())
                    .flex_none()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            if !this.is_deep_active(cx) {
                                this.click_sort_column(SortColumn::Type, cx);
                            }
                        }),
                    ),
                )
                .child(
                    label_cell(
                        "picker-col-size",
                        || "picker-col-size".to_owned(),
                        "Size".into(),
                        sorted_for(SortColumn::Size),
                        !deep_active,
                    )
                    .w(theme::col_size())
                    .flex_none()
                    .justify_end()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            if !this.is_deep_active(cx) {
                                this.click_sort_column(SortColumn::Size, cx);
                            }
                        }),
                    ),
                );
        }

        row.into_any_element()
    }

    fn render_new_folder_bar(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.creating_folder {
            return None;
        }
        let focused = self
            .new_folder_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window);
        Some(
            div()
                .id("picker-new-folder-bar")
                .debug_selector(|| "picker-new-folder-bar".to_owned())
                .flex_none()
                .mx(theme::s_12())
                .mb(theme::s_8())
                .px(theme::s_12())
                .py(theme::s_8())
                .rounded(theme::r_8())
                .bg(theme::glass_well())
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
                        .border_1()
                        .border_color(if focused {
                            theme::signal()
                        } else {
                            theme::clear()
                        })
                        .bg(theme::glass_card())
                        .cursor_text()
                        .flex()
                        .items_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, window, cx| {
                                let focus = this.new_folder_input.read(cx).focus_handle(cx);
                                if !focus.is_focused(window) {
                                    window.focus(&focus, cx);
                                }
                            }),
                        )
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
                .mx(theme::s_12())
                .mb(theme::s_8())
                .px(theme::s_12())
                .py(theme::s_8())
                .rounded(theme::r_8())
                .bg(theme::danger_wash(false))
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
                        .font_weight(theme::FW_STRONG)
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
        let item_count = self.item_count(cx);
        let row_count = self.list_row_count(cx);
        let mode = self.view_mode;
        let deep_active = self.is_deep_active(cx);
        let has_query = !self.filter_input.read(cx).text().trim().is_empty();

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
        } else if item_count == 0 {
            let empty_msg = if self.is_deep_scanning(cx) {
                "Deep searching subfolders…"
            } else if self.loading && !deep_active {
                "Loading folder…"
            } else if deep_active {
                "No matches found in subfolders."
            } else if has_query || self.kind_filter != PickerKindFilter::All {
                "No items match in this folder."
            } else if self.request.mode.is_folder() {
                "No subfolders here — click Select Folder to pick this folder."
            } else {
                "This folder is empty."
            };
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(theme::s_12())
                .child(
                    div()
                        .text_size(theme::fs_13())
                        .text_color(theme::text_subtle())
                        .child(SharedString::from(empty_msg)),
                )
                .when(has_query && !self.deep_search, |d| {
                    d.child(
                        Button::new("picker-try-deep", "Search all subfolders")
                            .variant(ButtonVariant::Soft)
                            .size(ButtonSize::Small)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_deep_search(true, cx);
                            })),
                    )
                })
                .into_any_element()
        } else {
            let entity = cx.entity();
            uniform_list(
                "picker-file-list",
                row_count,
                move |range: Range<usize>, _window, cx| {
                    entity.update(cx, |this, cx| match mode {
                        PickerViewMode::Details => this.render_detail_rows(range, scale, cx),
                        PickerViewMode::Grid => this.render_grid_rows(range, scale, cx),
                    })
                },
            )
            .size_full()
            .track_scroll(&self.scroll)
            .into_any_element()
        };

        let fade_key = usize::try_from(self.generation)
            .unwrap_or(0)
            .wrapping_mul(8)
            .wrapping_add(usize::from(mode == PickerViewMode::Grid) * 2)
            .wrapping_add(usize::from(deep_active));

        // Dedicated `"ArkePickerList"` focus container: all list-only shortcuts live here so they
        // never collide with focused TextInputs.
        div()
            .id("picker-list-region")
            .key_context(LIST_CONTEXT)
            .track_focus(&self.list_focus)
            .flex_1()
            .min_h_0()
            .py(theme::s_4())
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                this.handle_type_to_filter(event, window, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerMoveLeft, _, cx| {
                if this.view_mode == PickerViewMode::Grid {
                    this.move_cursor(-1, false, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PickerExtendUp, _, cx| {
                let step = if this.view_mode == PickerViewMode::Grid {
                    -(this.grid_cols() as isize)
                } else {
                    -1
                };
                this.move_cursor(step, true, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerExtendDown, _, cx| {
                let step = if this.view_mode == PickerViewMode::Grid {
                    this.grid_cols() as isize
                } else {
                    1
                };
                this.move_cursor(step, true, cx);
            }))
            .on_action(cx.listener(|this, _: &PickerMoveHome, _, cx| {
                if this.item_count(cx) > 0 {
                    this.select_single(0, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &PickerMoveEnd, _, cx| {
                if let Some(last) = this.item_count(cx).checked_sub(1) {
                    this.select_single(last, cx);
                }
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
                    if this.view_mode == PickerViewMode::Grid {
                        this.move_cursor(1, false, cx);
                    } else if let Some(cur) = this.cursor
                        && let Some((is_dir, full_path)) = this
                            .item_at(cur, cx)
                            .map(|item| (item.entry.is_dir_like(), item.full_path))
                        && is_dir
                    {
                        this.navigate(full_path, PickerNav::Push, cx);
                        window.focus(&this.list_focus, cx);
                    }
                }),
            )
            .on_action(cx.listener(|this, _: &PickerSelectAll, _, cx| {
                let count = this.item_count(cx);
                if this.request.multiple && count > 0 {
                    this.selected = (0..count).collect();
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    window.focus(&this.list_focus, cx);
                    if this.sort_menu_open || this.filter_menu_open {
                        this.sort_menu_open = false;
                        this.filter_menu_open = false;
                        cx.notify();
                    }
                }),
            )
            .child(div().size_full().child(content).with_animation(
                ("picker-list-fade", fade_key),
                gpui::Animation::new(crate::motion::FAST).with_easing(crate::motion::ease_out),
                |el, t| el.opacity(0.45 + 0.55 * t),
            ))
            .into_any_element()
    }

    fn render_detail_rows(
        &mut self,
        range: Range<usize>,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let icon_side: Pixels = theme::icon_lg();
        let px_side = icon_source_px(f32::from(icon_side), scale);
        let show_file_cols = !self.request.mode.is_folder();
        let deep_active = self.is_deep_active(cx);

        let mut badge_keys: Vec<Option<MediaKey>> = Vec::with_capacity(range.len());
        let mut wanted: Vec<MediaKey> = Vec::new();
        for vis_ix in range.clone() {
            let key = self
                .item_at(vis_ix, cx)
                .and_then(|item| MediaKey::app_badge(item.entry, px_side));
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
            let Some((entry, full_path, rel_dir, snippet)) = self.item_at(vis_ix, cx).map(|item| {
                (
                    item.entry.clone(),
                    item.full_path,
                    item.rel_dir,
                    item.snippet.map(str::to_owned),
                )
            }) else {
                continue;
            };
            let is_selected = self.selected.contains(&vis_ix);
            let is_cursor = self.cursor == Some(vis_ix);
            let app_logo = badge_keys[offset].as_ref().and_then(|k| media.get(k));
            let icon_el: AnyElement = if entry.is_dir_like() {
                folder_icon(&self.media, full_path, icon_side).into_any_element()
            } else if let Some(logo) = app_logo {
                img(logo)
                    .size(icon_side)
                    .flex_none()
                    .rounded(theme::r_4())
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
                theme::signal_tint()
            } else if is_cursor {
                theme::glass_hover()
            } else {
                theme::clear()
            };

            let subtitle = snippet.or(rel_dir);
            let row_height = if deep_active && subtitle.is_some() {
                theme::scaled_px(46.)
            } else {
                theme::scaled_px(38.)
            };

            let mut name_col = div().flex_1().min_w_0().flex().flex_col().child(
                div()
                    .text_size(theme::fs_13())
                    .font_weight(if entry.is_dir_like() || is_selected {
                        theme::FW_STRONG
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(theme::text())
                    .truncate()
                    .child(SharedString::from(entry.name.to_string())),
            );
            if let Some(sub) = subtitle {
                name_col = name_col.child(
                    div()
                        .text_size(theme::fs_11())
                        .text_color(theme::text_subtle())
                        .truncate()
                        .child(SharedString::from(sub)),
                );
            }

            let mut row = div()
                .id(("picker-row", vis_ix))
                .debug_selector(move || format!("picker-row-{vis_ix}"))
                .relative()
                .h(row_height)
                .mx(theme::s_8())
                .px(theme::s_12())
                .rounded(theme::r_row())
                .border_1()
                .border_color(if is_selected {
                    theme::signal()
                } else {
                    theme::clear()
                })
                .flex()
                .items_center()
                .gap(theme::s_12())
                .cursor_pointer()
                .bg(row_bg)
                .hover(|s| {
                    if is_selected {
                        s
                    } else {
                        s.bg(theme::glass_hover())
                    }
                })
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
                        cx.stop_propagation();
                    }),
                )
                .when(is_selected, |d| {
                    d.child(
                        div()
                            .absolute()
                            .left(theme::s_2())
                            .w(theme::s_2())
                            .h(theme::s_16())
                            .rounded(theme::R_FULL)
                            .bg(theme::signal()),
                    )
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(theme::s_8())
                        .child(icon_el)
                        .child(name_col),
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

    /// Calm, borderless floating Visual Folder & Media Grid (default for choosing folders):
    /// - Zero boxy clutter behind unselected items — pure Smooth floating glass breathing room
    /// - Big 58px sculpted folders, 96×72px framed gallery thumbnails, and crisp 48px default-app logos
    /// - Clean 2-line centered wrapping labels + quiet muted metadata
    fn render_grid_rows(
        &mut self,
        range: Range<usize>,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let cols = self.grid_cols();
        let thumb_w = theme::scaled_px(96.);
        let thumb_h = theme::scaled_px(70.);
        let folder_side = theme::scaled_px(58.);
        let app_side = theme::scaled_px(46.);
        let thumb_px = icon_source_px(f32::from(thumb_w), scale).max(112);
        let badge_px = icon_source_px(f32::from(app_side), scale);
        let total = self.item_count(cx);

        let mut wanted: Vec<MediaKey> = Vec::new();
        let mut keys: Vec<(usize, Option<MediaKey>, Option<MediaKey>)> = Vec::new();
        for grid_row in range.clone() {
            let start = grid_row * cols;
            let end = (start + cols).min(total);
            for vis_ix in start..end {
                let (thumb_key, badge_key) =
                    self.item_at(vis_ix, cx).map_or((None, None), |item| {
                        let t = MediaKey::sized(&item.parent_dir, item.entry, Some(thumb_px));
                        let b = MediaKey::app_badge(item.entry, badge_px);
                        (t, b)
                    });
                if let Some(ref k) = thumb_key
                    && !wanted.contains(k)
                {
                    wanted.push(k.clone());
                }
                if let Some(ref k) = badge_key
                    && !wanted.contains(k)
                {
                    wanted.push(k.clone());
                }
                keys.push((vis_ix, thumb_key, badge_key));
            }
        }
        if !wanted.is_empty() {
            let view = cx.entity_id();
            self.media.update(cx, |m, cx| m.want(view, wanted, cx));
        }

        let media = self.media.read(cx);
        let mut key_iter = keys.into_iter().peekable();
        let mut rows = Vec::with_capacity(range.len());

        for grid_row in range {
            let start = grid_row * cols;
            let mut row_el = div()
                .id(("picker-grid-row", grid_row))
                .h(theme::scaled_px(142.))
                .px(theme::s_12())
                .pb(theme::s_8())
                .flex()
                .flex_row()
                .gap(theme::s_8());

            for slot in 0..cols {
                let vis_ix = start + slot;
                let Some((entry, full_path, rel_dir)) = self
                    .item_at(vis_ix, cx)
                    .map(|item| (item.entry.clone(), item.full_path, item.rel_dir))
                else {
                    row_el = row_el.child(div().flex_1().min_w_0());
                    continue;
                };
                let (thumb_key, badge_key) = match key_iter.peek() {
                    Some(&(ix, _, _)) if ix == vis_ix => {
                        let (_, t, b) = key_iter.next().unwrap();
                        (t, b)
                    }
                    _ => (None, None),
                };
                let is_selected = self.selected.contains(&vis_ix);
                let is_cursor = self.cursor == Some(vis_ix);
                let thumb = thumb_key.as_ref().and_then(|k| media.get(k));
                let app_logo = badge_key.as_ref().and_then(|k| media.get(k));

                // Tailored stage: folders float clean and iconic; media thumbnails sit in a
                // crisp gallery frame; files with default-app logos sit cleanly in a soft well.
                let art_stage: AnyElement = if let Some(pic) = thumb {
                    div()
                        .w(thumb_w)
                        .h(thumb_h)
                        .rounded(theme::r_8())
                        .bg(theme::glass_well())
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            img(pic)
                                .size_full()
                                .rounded(theme::r_8())
                                .object_fit(gpui::ObjectFit::Contain),
                        )
                        .into_any_element()
                } else if entry.is_dir_like() {
                    div()
                        .h(thumb_h)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(folder_icon(&self.media, full_path, folder_side))
                        .into_any_element()
                } else if let Some(logo) = app_logo {
                    div()
                        .w(theme::scaled_px(72.))
                        .h(thumb_h)
                        .rounded(theme::r_8())
                        .bg(theme::glass_well())
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            img(logo)
                                .size(app_side)
                                .rounded(theme::r_8())
                                .object_fit(gpui::ObjectFit::Contain),
                        )
                        .into_any_element()
                } else {
                    let look = Look::of(file_kind(&entry), entry.extension());
                    div()
                        .w(theme::scaled_px(72.))
                        .h(thumb_h)
                        .rounded(theme::r_8())
                        .bg(theme::glass_well())
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(file_icons::icon(look, app_side))
                        .into_any_element()
                };

                // Zero repetitive box clutter at rest: float cleanly on the Smooth glass island!
                let tile_bg = if is_selected {
                    theme::signal_tint()
                } else if is_cursor {
                    theme::glass_hover()
                } else {
                    theme::clear()
                };

                let subtitle = rel_dir
                    .or_else(|| (!entry.is_dir_like()).then(|| format_size_column(entry.size)));

                row_el = row_el.child(
                    div()
                        .id(("picker-row", vis_ix))
                        .debug_selector(move || format!("picker-row-{vis_ix}"))
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .px(theme::s_8())
                        .py(theme::s_8())
                        .rounded(theme::r_8())
                        .border_1()
                        .border_color(if is_selected {
                            theme::signal()
                        } else {
                            theme::clear()
                        })
                        .bg(tile_bg)
                        .hover(|s| if is_selected { s } else { s.bg(theme::glass_hover()) })
                        .cursor_pointer()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_start()
                        .gap(theme::s_6())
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
                                cx.stop_propagation();
                            }),
                        )
                        .child(art_stage)
                        .child(
                            div()
                                .w_full()
                                .max_h(theme::scaled_px(32.))
                                .overflow_hidden()
                                .line_clamp(2)
                                .text_center()
                                .text_size(theme::fs_12())
                                .line_height(relative(1.25))
                                .font_weight(if is_selected || entry.is_dir_like() {
                                    theme::FW_STRONG
                                } else {
                                    FontWeight::NORMAL
                                })
                                .text_color(theme::text())
                                .child(SharedString::from(entry.name.to_string())),
                        )
                        .when_some(subtitle, |d, sub| {
                            d.child(
                                div()
                                    .w_full()
                                    .text_center()
                                    .text_size(theme::fs_11())
                                    .text_color(theme::text_subtle())
                                    .truncate()
                                    .child(SharedString::from(sub)),
                            )
                        })
                        // Smooth bottom line running indicator on selected grid tile.
                        .when(is_selected, |d| {
                            d.child(
                                div()
                                    .absolute()
                                    .bottom(theme::s_2())
                                    .w(theme::s_24())
                                    .h(theme::s_2())
                                    .rounded(theme::R_FULL)
                                    .bg(theme::signal()),
                            )
                        }),
                );
            }

            rows.push(row_el.into_any_element());
        }
        rows
    }

    /// Optional right-hand Live Preview floating Smooth glass island showing a large rounded
    /// live thumbnail / default-app logo, clean metadata, and one-click Copy Path.
    fn render_preview_island(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.preview_open {
            return None;
        }
        let scale = window.scale_factor();
        let stage_side = theme::scaled_px(164.);
        let icon_side = theme::scaled_px(76.);
        let thumb_px = icon_source_px(f32::from(stage_side), scale).max(192);
        let badge_px = icon_source_px(f32::from(icon_side), scale);

        let active_ix = self.cursor.or_else(|| self.selected.iter().next().copied());
        let selected_item = active_ix.and_then(|ix| {
            self.item_at(ix, cx).map(|item| {
                (
                    item.entry.clone(),
                    item.full_path,
                    item.parent_dir,
                    item.rel_dir,
                )
            })
        });

        let body: AnyElement = if let Some((entry, full_path, parent_dir, rel_dir)) = selected_item
        {
            let thumb_key = MediaKey::sized(&parent_dir, &entry, Some(thumb_px));
            let badge_key = MediaKey::app_badge(&entry, badge_px);
            let mut want = Vec::new();
            if let Some(ref k) = thumb_key {
                want.push(k.clone());
            }
            if let Some(ref k) = badge_key {
                want.push(k.clone());
            }
            if !want.is_empty() {
                let view = cx.entity_id();
                self.media.update(cx, |m, cx| m.want(view, want, cx));
            }
            let media = self.media.read(cx);
            let thumb = thumb_key.as_ref().and_then(|k| media.get(k));
            let app_logo = badge_key.as_ref().and_then(|k| media.get(k));

            let visual: AnyElement = if let Some(pic) = thumb {
                img(pic)
                    .size(stage_side)
                    .rounded(theme::r_8())
                    .object_fit(gpui::ObjectFit::Contain)
                    .into_any_element()
            } else if entry.is_dir_like() {
                folder_icon(&self.media, full_path, icon_side).into_any_element()
            } else if let Some(logo) = app_logo {
                img(logo)
                    .size(icon_side)
                    .rounded(theme::r_8())
                    .object_fit(gpui::ObjectFit::Contain)
                    .into_any_element()
            } else {
                let look = Look::of(file_kind(&entry), entry.extension());
                file_icons::icon(look, icon_side)
            };

            let kind_str = type_label(&entry);
            let size_str = if entry.is_dir_like() {
                "Folder".to_owned()
            } else {
                format_size_column(entry.size)
            };
            let mod_str = entry
                .modified
                .map(|t| self.services.shell.format_time_short(t))
                .unwrap_or_else(|| "—".to_owned());

            div()
                .flex_1()
                .min_h_0()
                .p(theme::s_16())
                .flex()
                .flex_col()
                .gap(theme::s_12())
                .child(
                    div()
                        .w_full()
                        .h(theme::scaled_px(184.))
                        .rounded(theme::r_8())
                        .bg(theme::glass_well())
                        .flex()
                        .items_center()
                        .justify_center()
                        .overflow_hidden()
                        .child(visual),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(theme::s_2())
                        .child(
                            div()
                                .text_size(theme::fs_14())
                                .font_weight(theme::FW_STRONG)
                                .text_color(theme::text())
                                .truncate()
                                .child(SharedString::from(entry.name.to_string())),
                        )
                        .when_some(rel_dir, |d, sub| {
                            d.child(
                                div()
                                    .text_size(theme::fs_11())
                                    .text_color(theme::text_subtle())
                                    .truncate()
                                    .child(SharedString::from(sub)),
                            )
                        }),
                )
                .child(div().border_b_1().border_color(theme::glass_divider()))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(theme::s_8())
                        .child(self.render_meta_row("Type", &kind_str))
                        .child(self.render_meta_row("Size", &size_str))
                        .child(self.render_meta_row("Modified", &mod_str)),
                )
                .child(div().flex_1())
                .child(
                    Button::new("picker-preview-copy-path", "Copy Path")
                        .variant(ButtonVariant::Soft)
                        .size(ButtonSize::Small)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.copy_selected_paths(cx);
                        })),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .px(theme::s_16())
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child("Select an item to preview")
                .into_any_element()
        };

        Some(
            div()
                .id("picker-preview-island")
                .debug_selector(|| "picker-preview-island".to_owned())
                .w(theme::width_for_text(252.))
                .flex_none()
                .h_full()
                .rounded(theme::r_paper())
                .bg(theme::glass_card())
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(body)
                .into_any_element(),
        )
    }

    fn render_meta_row(&self, label: &str, value: &str) -> AnyElement {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(theme::s_8())
            .child(
                div()
                    .flex_none()
                    .text_size(theme::fs_12())
                    .text_color(theme::text_subtle())
                    .child(SharedString::from(label.to_owned())),
            )
            .child(
                div()
                    .min_w_0()
                    .text_size(theme::fs_12())
                    .font_weight(theme::FW_STRONG)
                    .text_color(theme::text_muted())
                    .truncate()
                    .child(SharedString::from(value.to_owned())),
            )
            .into_any_element()
    }

    /// Flat, shadowless Smooth floating Sort popover anchored under the command bar.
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
            .top(theme::h_bar() + theme::scaled_px(40.))
            .right(theme::s_12())
            .w(theme::width_for_text(204.))
            .p(theme::s_6())
            .rounded(theme::r_12())
            .bg(theme::glass_popover())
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
                    .border_color(theme::glass_divider()),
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
                    .border_color(theme::glass_divider()),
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

    /// Flat, shadowless Smooth floating Filter popover anchored above the footer.
    fn render_filter_popover(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut menu = div()
            .id("picker-filter-menu")
            .debug_selector(|| "picker-filter-menu".to_owned())
            .absolute()
            .bottom(theme::h_bar() + theme::s_16())
            .right(theme::s_12())
            .p(theme::s_6())
            .rounded(theme::r_12())
            .bg(theme::glass_popover())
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
            .rounded(theme::r_8())
            .flex()
            .items_center()
            .justify_between()
            .gap(theme::s_12())
            .cursor_pointer()
            .bg(if checked {
                theme::glass_hover()
            } else {
                theme::clear()
            })
            .hover(|s| s.bg(theme::glass_hover()))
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
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut footer = div()
            .id("picker-footer")
            .flex_none()
            .flex()
            .flex_col()
            .px(theme::s_16())
            .py(theme::s_12())
            .gap(theme::s_6())
            .border_t_1()
            .border_color(theme::glass_divider());

        if let Some(err) = &self.status_error {
            footer = footer.child(
                div()
                    .text_size(theme::fs_12())
                    .font_weight(theme::FW_STRONG)
                    .text_color(theme::danger())
                    .child(SharedString::from(err.clone())),
            );
        } else if let Some(notice) = &self.status_notice {
            footer = footer.child(
                div()
                    .text_size(theme::fs_12())
                    .font_weight(theme::FW_STRONG)
                    .text_color(theme::signal())
                    .child(SharedString::from(notice.clone())),
            );
        }

        let hint = |key: &'static str, label: &'static str| {
            div()
                .flex()
                .items_center()
                .gap(theme::s_4())
                .child(Keycap::new(key))
                .child(
                    div()
                        .text_size(theme::fs_11())
                        .text_color(theme::text_subtle())
                        .child(label),
                )
        };

        let left_slot: AnyElement = if self.request.mode.is_save() {
            let label = self
                .request
                .file_name_label
                .as_deref()
                .map(|s| s.replace('&', ""))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "File name".to_owned());
            let name_focused = self.name_input.read(cx).focus_handle(cx).is_focused(window);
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
                        .font_weight(theme::FW_STRONG)
                        .text_color(theme::text_muted())
                        .child(SharedString::from(label)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(theme::h_ctl())
                        .px(theme::s_12())
                        .rounded(theme::r_8())
                        .border_1()
                        .border_color(if name_focused {
                            theme::signal()
                        } else {
                            theme::clear()
                        })
                        .bg(theme::glass_well())
                        .cursor_text()
                        .flex()
                        .items_center()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _: &MouseDownEvent, window, cx| {
                                let focus = this.name_input.read(cx).focus_handle(cx);
                                if !focus.is_focused(window) {
                                    window.focus(&focus, cx);
                                }
                            }),
                        )
                        .child(div().flex_1().min_w_0().child(self.name_input.clone())),
                )
                .into_any_element()
        } else if self.request.mode.is_folder() {
            // Reassuring Smooth pill showing the exact folder that Select Folder will confirm.
            let target_name = self.selected_folder_target_label(cx);
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(theme::s_8())
                .child(
                    div()
                        .min_w_0()
                        .max_w(theme::width_for_text(320.))
                        .h(theme::h_ctl_sm())
                        .px(theme::s_12())
                        .rounded(theme::r_8())
                        .bg(theme::glass_well())
                        .flex()
                        .items_center()
                        .gap(theme::s_6())
                        .child(
                            svg()
                                .path(Icon::Folder.path())
                                .size(theme::icon_sm())
                                .flex_none()
                                .text_color(theme::signal()),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .text_size(theme::fs_12())
                                .font_weight(theme::FW_STRONG)
                                .text_color(theme::text())
                                .truncate()
                                .child(SharedString::from(target_name)),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(theme::fs_11())
                        .text_color(theme::text_subtle())
                        .truncate()
                        .child(SharedString::from(self.selection_summary(cx))),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(theme::s_12())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(theme::s_12())
                        .overflow_hidden()
                        .child(hint("Enter", "Open"))
                        .child(hint("Alt+P", "Preview"))
                        .child(hint("Esc", "Close")),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(theme::fs_11())
                        .text_color(theme::text_subtle())
                        .truncate()
                        .child(SharedString::from(self.selection_summary(cx))),
                )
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

        footer = footer.child(row);
        if self.request.mode.is_save() {
            footer = footer.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(theme::s_12())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(theme::s_12())
                            .child(hint("Enter", "Save"))
                            .child(hint("Alt+P", "Preview"))
                            .child(hint("Esc", "Close")),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(theme::fs_11())
                            .text_color(theme::text_subtle())
                            .child(SharedString::from(self.selection_summary(cx))),
                    ),
            );
        }

        footer.into_any_element()
    }

    fn selection_summary(&self, cx: &gpui::App) -> String {
        let total = self.item_count(cx);
        let unit = if self.request.mode.is_folder() {
            if total == 1 { "folder" } else { "folders" }
        } else if total == 1 {
            "item"
        } else {
            "items"
        };
        let total_label = format!("{} {unit}", format_count(total));
        let count = self.selected.len();
        if count == 0 || self.request.mode.is_folder() {
            return total_label;
        }
        if count == 1
            && let Some(&ix) = self.selected.iter().next()
            && let Some(item) = self.item_at(ix, cx)
        {
            return format!("{total_label} · {}", item.entry.name);
        }
        format!("{total_label} · {count} selected")
    }
}
